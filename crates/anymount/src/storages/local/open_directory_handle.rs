use super::{
    file_system_browser::{call, resolve_child_directory},
    parse_local_source,
};
use js_sys::{Array, Promise, Reflect};
use wasm_bindgen::{JsCast, JsValue, closure::Closure, prelude::wasm_bindgen};
use wasm_bindgen_futures::JsFuture;
use web_sys::{IdbDatabase, IdbFactory, IdbTransactionMode};

const DATABASE: &str = "anymount-browser";
const STORE: &str = "directory-handles";

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(
        typescript_type = "({ parentHandle: FileSystemDirectoryHandle } & ({ childName: string; source?: never } | { source: string; childName?: never }))"
    )]
    pub type DirectoryHandleOptions;
}

/// Saves a parent directory handle in IndexedDB and returns its local source.
///
/// Supply `childName` to create a UUIDv4 source, or `source` to reuse an
/// existing source. A named child must exist under `parentHandle` before a
/// handle is saved or replaced.
///
/// # Errors
///
/// Returns an error for invalid options, inaccessible directories, or failures
/// to generate a UUID or save the handle.
#[wasm_bindgen]
pub async fn save_directory_handle(
    options: &DirectoryHandleOptions,
) -> Result<String, JsValue> {
    let options: &JsValue = options.as_ref();
    if !options.is_object() {
        return Err(js_error(
            "SetupError",
            "expected directory handle options",
        ));
    }
    let source = Reflect::get(options, &"source".into())?;
    let child_name = Reflect::get(options, &"childName".into())?;
    let invalid_source = || {
        js_error(
            "SetupError",
            "expected exactly one of source or childName as a string",
        )
    };
    let source = match (source.is_undefined(), child_name.is_undefined()) {
        (false, true) => source.as_string().ok_or_else(invalid_source)?,
        (true, false) => {
            let child_name =
                child_name.as_string().ok_or_else(invalid_source)?;
            let crypto = Reflect::get(&js_sys::global(), &"crypto".into())?;
            let uuid_error =
                || js_error("SetupError", "could not generate a UUIDv4");
            let uuid = call(&crypto, "randomUUID", &Array::new())
                .map_err(|_| uuid_error())?
                .as_string()
                .ok_or_else(uuid_error)?;
            format!("root:{uuid}/{child_name}")
        }
        _ => return Err(invalid_source()),
    };
    let (key, child) = parse_local_source(&source)
        .ok_or_else(|| js_error("SetupError", "invalid local source path"))?;
    let parent_handle = Reflect::get(options, &"parentHandle".into())?;
    if !parent_handle.is_object()
        || Reflect::get(&parent_handle, &"kind".into())? != "directory"
        || !Reflect::get(&parent_handle, &"getDirectoryHandle".into())?
            .is_function()
    {
        return Err(js_error("SetupError", "expected a directory handle"));
    }
    if let Some(child) = child {
        let child_handle =
            resolve_child_directory(&parent_handle, child).await?;
        if !child_handle.is_object()
            || Reflect::get(&child_handle, &"kind".into())? != "directory"
        {
            return Err(js_error(
                "SetupError",
                "expected a child directory handle",
            ));
        }
    }
    open_directory_handle(&JsValue::from_str(key), Some(parent_handle))
        .await
        .map_err(|_| {
            js_error(
                "DirectoryHandleStorageError",
                "could not save the directory handle in IndexedDB",
            )
        })?;
    Ok(source)
}

fn js_error(name: &str, message: &str) -> JsValue {
    let error = js_sys::Error::new(message);
    error.set_name(name);
    error.into()
}

pub async fn open_directory_handle(
    identity: &JsValue,
    selected: Option<JsValue>,
) -> Result<JsValue, JsValue> {
    let factory = Reflect::get(&js_sys::global(), &"indexedDB".into())?;
    if !factory.is_object() {
        return Err(JsValue::from_str("IndexedDB is unavailable"));
    }
    let request = factory
        .unchecked_into::<IdbFactory>()
        .open_with_u32(DATABASE, 1)?;
    let upgrade = Closure::once({
        let request = request.clone();
        move || {
            let created = request.result().and_then(|database| {
                database
                    .unchecked_into::<IdbDatabase>()
                    .create_object_store(STORE)
            });
            if created.is_err()
                && let Some(transaction) = request.transaction()
            {
                let _ = transaction.abort();
            }
        }
    });
    request.set_onupgradeneeded(Some(upgrade.as_ref().unchecked_ref()));
    let opened = JsFuture::from(Promise::new(&mut |resolve, reject| {
        request.set_onsuccess(Some(&resolve));
        request.set_onerror(Some(&reject));
    }))
    .await;
    request.set_onupgradeneeded(None);
    opened?;
    let database = request.result()?.unchecked_into::<IdbDatabase>();

    let result = async {
        let mode = if selected.is_some() {
            IdbTransactionMode::Readwrite
        } else {
            IdbTransactionMode::Readonly
        };
        let transaction =
            database.transaction_with_str_and_mode(STORE, mode)?;
        let store = transaction.object_store(STORE)?;
        let request = match &selected {
            Some(handle) => store.put_with_key(handle, identity)?,
            None => store.get(identity)?,
        };
        JsFuture::from(Promise::new(&mut |resolve, reject| {
            transaction.set_oncomplete(Some(&resolve));
            transaction.set_onabort(Some(&reject));
        }))
        .await?;
        match selected {
            Some(handle) => Ok(handle),
            None => request.result(),
        }
    }
    .await;
    database.close();
    result
}

#[cfg(test)]
mod tests {
    use super::{
        DirectoryHandleOptions, open_directory_handle, parse_local_source,
        save_directory_handle,
    };
    use crate::test_utils::mock_directory_handle_store;
    use js_sys::{Error, Function, Object, Reflect};
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_test::wasm_bindgen_test;

    fn options(
        parent: &JsValue,
        fields: &[(&str, &str)],
    ) -> DirectoryHandleOptions {
        let options = Object::new();
        Reflect::set(&options, &"parentHandle".into(), parent)
            .expect("set parent handle");
        for (field, value) in fields {
            Reflect::set(&options, &(*field).into(), &(*value).into())
                .expect("set source option");
        }
        options.unchecked_into()
    }

    #[wasm_bindgen_test]
    async fn creates_and_reuses_uuid_sources() {
        let (restore, handles) = mock_directory_handle_store();
        let create = Function::new_no_args(
            "return { kind: 'directory', async getDirectoryHandle(name) { if (name !== 'notes') throw new DOMException('missing', 'NotFoundError'); return { kind: 'directory' }; } }",
        );
        let parent = create.call0(&JsValue::UNDEFINED).expect("parent handle");
        let replacement = create
            .call0(&JsValue::UNDEFINED)
            .expect("replacement handle");

        for fields in [
            &[][..],
            &[("source", "/parent/notes"), ("childName", "notes")][..],
            &[("childName", "nested/notes")][..],
        ] {
            let error = save_directory_handle(&options(&parent, fields))
                .await
                .expect_err("invalid options");
            assert_eq!(error.unchecked_into::<Error>().name(), "SetupError");
        }
        assert!(
            save_directory_handle(&options(
                &parent,
                &[("childName", "missing")]
            ))
            .await
            .is_err()
        );
        assert_eq!(handles.size(), 0);

        let source =
            save_directory_handle(&options(&parent, &[("childName", "notes")]))
                .await
                .expect("create source");
        assert!(source.starts_with("root:"));
        let (key, child) =
            parse_local_source(&source).expect("generated UUIDv4 source");
        assert_eq!(child, Some("notes"));
        assert_eq!(handles.get(&key.into()), parent);

        let rebound = save_directory_handle(&options(
            &replacement,
            &[("source", &source)],
        ))
        .await
        .expect("replace handle");
        assert_eq!(rebound, source);
        assert_eq!(handles.size(), 1);
        assert_eq!(handles.get(&key.into()), replacement);
        restore
            .call0(&JsValue::UNDEFINED)
            .expect("restore IndexedDB global");
    }

    #[wasm_bindgen_test]
    async fn saves_only_valid_handles_and_propagates_transaction_aborts() {
        let (restore, _) = mock_directory_handle_store();
        let directory = Function::new_no_args(
            "return { kind: 'directory', async getDirectoryHandle(name) { if (name !== 'child') throw new Error('missing'); return { kind: 'directory' }; } }",
        )
        .call0(&JsValue::UNDEFINED)
        .expect("directory handle");

        let source = [("source", "/workspace/child")];
        assert_eq!(
            save_directory_handle(&options(&directory, &source))
                .await
                .expect("save selected directory"),
            "/workspace/child",
        );
        let invalid =
            save_directory_handle(&options(&Object::new().into(), &source))
                .await
                .expect_err("invalid replacement");
        assert_eq!(invalid.unchecked_into::<Error>().name(), "SetupError");
        assert_eq!(
            open_directory_handle(&"/workspace".into(), None)
                .await
                .expect("read saved directory"),
            directory
        );

        let wrong_parent = Function::new_no_args(
            "return { kind: 'directory', async getDirectoryHandle() { throw new Error('missing'); } }",
        )
        .call0(&JsValue::UNDEFINED)
        .expect("wrong parent");
        assert!(
            save_directory_handle(&options(&wrong_parent, &source))
                .await
                .is_err()
        );
        assert_eq!(
            open_directory_handle(&"/workspace".into(), None)
                .await
                .expect("read unchanged directory"),
            directory
        );
        let file_child = Function::new_no_args(
            "return { kind: 'directory', async getDirectoryHandle() { return { kind: 'file' }; } }",
        )
        .call0(&JsValue::UNDEFINED)
        .expect("file child");
        assert!(
            save_directory_handle(&options(&file_child, &source))
                .await
                .is_err()
        );
        assert_eq!(
            open_directory_handle(&"/workspace".into(), None)
                .await
                .expect("read unchanged directory"),
            directory
        );
        let aborted = save_directory_handle(&options(
            &directory,
            &[("source", "/aborted/child")],
        ))
        .await
        .expect_err("transaction aborted");
        assert_eq!(
            aborted.unchecked_into::<Error>().name(),
            "DirectoryHandleStorageError"
        );
        assert!(
            open_directory_handle(&"/aborted".into(), None)
                .await
                .expect("read aborted selection")
                .is_undefined()
        );

        restore
            .call0(&JsValue::UNDEFINED)
            .expect("restore IndexedDB global");
    }
}

use super::{
    file_system_browser::{call, resolve_child_directory},
    folder_path, parse_path,
};
use crate::domain::StoragePath;
use js_sys::{Array, Promise, Reflect};
use wasm_bindgen::{JsCast, JsValue, closure::Closure, prelude::wasm_bindgen};
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    IdbDatabase, IdbFactory, IdbObjectStore, IdbRequest, IdbTransactionMode,
};

const DATABASE: &str = "anymount-browser";
const STORE: &str = "directory-handles";

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(
        typescript_type = "({ parentHandle: FileSystemDirectoryHandle } & ({ childName: string; source?: never; directory?: never } | { source: string; childName?: never; directory?: string }))"
    )]
    pub type DirectoryHandleOptions;
}

/// Saves a parent directory handle in IndexedDB and returns its local source.
///
/// Supply `childName` to create a UUIDv4 child source, or `source` to save a
/// handle for an explicit source. The source child and optional relative
/// `directory` must exist beneath `parentHandle`.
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
    let directory = Reflect::get(options, &"directory".into())?;
    let invalid_source = || {
        js_error(
            "SetupError",
            "expected exactly one of source or childName as a string",
        )
    };
    let source = match (source.is_undefined(), child_name.is_undefined()) {
        (false, true) => source.as_string().ok_or_else(invalid_source)?,
        (true, false) if directory.is_undefined() => {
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
    let parsed = parse_path(&source)
        .ok_or_else(|| js_error("SetupError", "invalid local source path"))?;
    let invalid_directory =
        || js_error("SetupError", "invalid relative directory path");
    let directory = if directory.is_undefined() {
        StoragePath::root()
    } else {
        folder_path(&directory.as_string().ok_or_else(invalid_directory)?)
            .map_err(|_| invalid_directory())?
    };
    let parent_handle = Reflect::get(options, &"parentHandle".into())?;
    if !parent_handle.is_object()
        || Reflect::get(&parent_handle, &"kind".into())? != "directory"
        || !Reflect::get(&parent_handle, &"getDirectoryHandle".into())?
            .is_function()
    {
        return Err(js_error("SetupError", "expected a directory handle"));
    }
    let mut child_handle = parent_handle.clone();
    for child in parsed
        .child_name
        .map(std::ffi::OsStr::new)
        .into_iter()
        .chain(directory.as_path().iter())
    {
        let name = child.to_str().ok_or_else(invalid_directory)?;
        child_handle = resolve_child_directory(&child_handle, name).await?;
        if !child_handle.is_object()
            || Reflect::get(&child_handle, &"kind".into())? != "directory"
        {
            return Err(js_error(
                "SetupError",
                "expected a child directory handle",
            ));
        }
    }
    directory_handle_request(IdbTransactionMode::Readwrite, |store| {
        store.put_with_key(&parent_handle, &JsValue::from_str(parsed.root_key))
    })
    .await
    .map_err(|_| {
        js_error(
            "DirectoryHandleStorageError",
            "could not save the directory handle in IndexedDB",
        )
    })?;
    Ok(source)
}

/// Removes a saved handle for a pending root-only UUID source.
///
/// # Errors
///
/// Returns an error for other source formats or on IndexedDB failure.
#[wasm_bindgen]
pub async fn forget_directory_handle(source: &str) -> Result<(), JsValue> {
    let parsed = parse_path(source)
        .filter(|parsed| {
            source.starts_with("root:") && parsed.child_name.is_none()
        })
        .ok_or_else(|| {
            js_error("SetupError", "expected a root-only UUID source")
        })?;
    directory_handle_request(IdbTransactionMode::Readwrite, |store| {
        store.delete(&JsValue::from_str(parsed.root_key))
    })
    .await
    .map_err(|_| {
        js_error(
            "DirectoryHandleStorageError",
            "could not remove the directory handle from IndexedDB",
        )
    })?;
    Ok(())
}

fn js_error(name: &str, message: &str) -> JsValue {
    let error = js_sys::Error::new(message);
    error.set_name(name);
    error.into()
}

pub async fn open_directory_handle(
    identity: &JsValue,
) -> Result<JsValue, JsValue> {
    directory_handle_request(IdbTransactionMode::Readonly, |store| {
        store.get(identity)
    })
    .await
}

async fn directory_handle_request(
    mode: IdbTransactionMode,
    operation: impl FnOnce(IdbObjectStore) -> Result<IdbRequest, JsValue>,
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
        let transaction =
            database.transaction_with_str_and_mode(STORE, mode)?;
        let request = operation(transaction.object_store(STORE)?)?;
        JsFuture::from(Promise::new(&mut |resolve, reject| {
            transaction.set_oncomplete(Some(&resolve));
            transaction.set_onabort(Some(&reject));
        }))
        .await?;
        request.result()
    }
    .await;
    database.close();
    result
}

#[cfg(test)]
mod tests {
    use super::{
        DirectoryHandleOptions, forget_directory_handle, open_directory_handle,
        parse_path, save_directory_handle,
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
            &[("childName", "notes"), ("directory", "nested")][..],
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
        let parsed = parse_path(&source).expect("generated UUIDv4 source");
        assert_eq!(parsed.child_name, Some("notes"));
        assert_eq!(handles.get(&parsed.root_key.into()), parent);

        let rebound = save_directory_handle(&options(
            &replacement,
            &[("source", &source)],
        ))
        .await
        .expect("replace handle");
        assert_eq!(rebound, source);
        assert_eq!(handles.size(), 1);
        assert_eq!(handles.get(&parsed.root_key.into()), replacement);
        restore
            .call0(&JsValue::UNDEFINED)
            .expect("restore IndexedDB global");
    }

    #[wasm_bindgen_test]
    async fn rebinding_checks_the_source_child_and_scope_before_replacing() {
        let (restore, handles) = mock_directory_handle_store();
        let make_handle = Function::new_with_args(
            "depth",
            r#"
            const names = ['notes', 'nested', 'target'];
            let child = { kind: 'directory' };
            while (depth) {
                const expected = names[--depth];
                const next = child;
                child = {
                    kind: 'directory',
                    async getDirectoryHandle(name) {
                        if (name !== expected) throw new DOMException('missing', 'NotFoundError');
                        return next;
                    }
                };
            }
            return child;
            "#,
        );
        let handle = |depth: u32| {
            make_handle
                .call1(&JsValue::UNDEFINED, &depth.into())
                .expect("directory handle")
        };
        let old_parent = handle(3);
        let replacement = handle(3);
        let incomplete = handle(2);
        let root = "root:550e8400-e29b-41d4-a716-446655440000";
        let legacy = "root:550e8400-e29b-41d4-a716-446655440000/notes";
        let parent_key = parse_path(legacy).expect("legacy source").root_key;
        save_directory_handle(&options(
            &old_parent,
            &[("source", legacy), ("directory", "nested/target")],
        ))
        .await
        .expect("save legacy source with scope");
        for (parent, directory) in [
            (&replacement, "nested/../target"),
            (&replacement, "nested//target"),
            (&replacement, ""),
            (&incomplete, "nested/target"),
        ] {
            assert!(
                save_directory_handle(&options(
                    parent,
                    &[("source", legacy), ("directory", directory)],
                ))
                .await
                .is_err()
            );
            assert_eq!(handles.get(&parent_key.into()), old_parent);
        }
        save_directory_handle(&options(
            &replacement,
            &[("source", legacy), ("directory", "nested/target")],
        ))
        .await
        .expect("rebind scoped legacy source");
        assert_eq!(handles.get(&parent_key.into()), replacement);
        assert!(handles.get(&root.into()).is_undefined());
        save_directory_handle(&options(&old_parent, &[("source", root)]))
            .await
            .expect("save root-only source");
        assert!(
            save_directory_handle(&options(
                &incomplete,
                &[("source", root), ("directory", "notes/nested/target")],
            ))
            .await
            .is_err()
        );
        assert_eq!(handles.get(&root.into()), old_parent);
        save_directory_handle(&options(
            &replacement,
            &[("source", root), ("directory", "notes/nested/target")],
        ))
        .await
        .expect("rebind scoped root-only source");
        assert_eq!(handles.get(&root.into()), replacement);

        for source in [legacy, parent_key, "/"] {
            assert!(forget_directory_handle(source).await.is_err());
        }
        forget_directory_handle(root)
            .await
            .expect("forget root-only source");
        assert!(handles.get(&root.into()).is_undefined());
        assert_eq!(handles.get(&parent_key.into()), replacement);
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
            open_directory_handle(&"/workspace".into())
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
            open_directory_handle(&"/workspace".into())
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
            open_directory_handle(&"/workspace".into())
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
            open_directory_handle(&"/aborted".into())
                .await
                .expect("read aborted selection")
                .is_undefined()
        );

        restore
            .call0(&JsValue::UNDEFINED)
            .expect("restore IndexedDB global");
    }
}

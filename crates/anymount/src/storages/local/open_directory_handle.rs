use super::{file_system_browser::resolve_child_directory, parse_local_source};
use js_sys::{Promise, Reflect};
use wasm_bindgen::{JsCast, JsValue, closure::Closure, prelude::wasm_bindgen};
use wasm_bindgen_futures::JsFuture;
use web_sys::{IdbDatabase, IdbFactory, IdbTransactionMode};

const DATABASE: &str = "anymount-browser";
const STORE: &str = "directory-handles";

/// Saves a parent directory handle in IndexedDB for a local source.
///
/// If the source names a child, checks that the child exists before replacing
/// any previously saved handle for the same key.
///
/// # Errors
///
/// Returns an error if the source, directory, or child is invalid or cannot
/// be accessed, or if persistence fails.
#[wasm_bindgen]
pub async fn save_directory_handle(
    source: &str,
    parent_handle: JsValue,
) -> Result<(), JsValue> {
    let (key, child) = parse_local_source(source)
        .ok_or_else(|| js_error("SetupError", "invalid local source path"))?;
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
    Ok(())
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
    use super::{open_directory_handle, save_directory_handle};
    use crate::test_utils::mock_directory_handle_store;
    use js_sys::{Error, Function, Object};
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_test::wasm_bindgen_test;

    #[wasm_bindgen_test]
    async fn saves_only_valid_handles_and_propagates_transaction_aborts() {
        let (restore, _) = mock_directory_handle_store();
        let directory = Function::new_no_args(
            "return { kind: 'directory', async getDirectoryHandle(name) { if (name !== 'child') throw new Error('missing'); return { kind: 'directory' }; } }",
        )
        .call0(&JsValue::UNDEFINED)
        .expect("directory handle");

        save_directory_handle("/workspace/child", directory.clone())
            .await
            .expect("save selected directory");
        let invalid =
            save_directory_handle("/workspace/child", Object::new().into())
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
            save_directory_handle("/workspace/child", wrong_parent)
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
            save_directory_handle("/workspace/child", file_child)
                .await
                .is_err()
        );
        assert_eq!(
            open_directory_handle(&"/workspace".into(), None)
                .await
                .expect("read unchanged directory"),
            directory
        );
        let uuid = "123e4567-e89b-42d3-a456-426614174000";
        save_directory_handle(&format!("root:{uuid}/child"), directory.clone())
            .await
            .expect("save UUID binding");
        assert_eq!(
            open_directory_handle(&uuid.into(), None)
                .await
                .expect("read UUID binding"),
            directory
        );
        let aborted = save_directory_handle("/aborted/child", directory)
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

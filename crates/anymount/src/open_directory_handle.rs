use js_sys::{Promise, Reflect};
use wasm_bindgen::{JsCast, JsValue, closure::Closure, prelude::wasm_bindgen};
use wasm_bindgen_futures::JsFuture;
use web_sys::{IdbDatabase, IdbFactory, IdbTransactionMode};

const DATABASE: &str = "anymount-browser";
const STORE: &str = "directory-handles";

/// Saves a browser directory handle under a storage configuration identity.
///
/// # Errors
///
/// Returns an error if the identity or handle is invalid or persistence fails.
#[wasm_bindgen]
pub async fn remember_directory_handle(
    identity: &str,
    handle: JsValue,
) -> Result<(), JsValue> {
    if identity.is_empty() || identity.len() > 256 {
        return Err(js_error(
            "SetupError",
            "invalid storage configuration identity",
        ));
    }
    if !handle.is_object()
        || Reflect::get(&handle, &"kind".into())? != "directory"
        || !Reflect::get(&handle, &"values".into())?.is_function()
    {
        return Err(js_error("SetupError", "expected a directory handle"));
    }
    open_directory_handle(&JsValue::from_str(identity), Some(handle))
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

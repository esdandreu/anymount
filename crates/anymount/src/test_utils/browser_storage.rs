use crate::{domain::Storage, storages::LocalStorage};
use wasm_bindgen::JsValue;

pub fn browser_storage(handle: JsValue) -> Box<dyn Storage> {
    Box::new(LocalStorage::from_directory_handle(handle))
}

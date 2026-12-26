use crate::{JsStorageConnector, domain::Storage, storages::LocalStorage};
use wasm_bindgen::JsValue;

pub fn browser_storage(handle: JsValue) -> Box<dyn Storage> {
    Box::new(LocalStorage::from_directory_handle(handle))
}

pub fn browser_connector(handle: JsValue) -> JsStorageConnector {
    JsStorageConnector::from_test_connector(Box::new(
        LocalStorage::connector_from_directory_handle(handle),
    ))
}

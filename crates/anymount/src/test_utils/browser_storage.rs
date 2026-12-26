use crate::{
    domain::{ConnectStorageError, Storage, StorageConnector},
    drivers::adapters::JsStorageConnector,
    storages::LocalStorage,
};
use wasm_bindgen::JsValue;

pub fn browser_storage(handle: JsValue) -> Box<dyn Storage> {
    Box::new(LocalStorage::from_directory_handle(handle))
}

pub fn browser_connector(handle: JsValue) -> JsStorageConnector {
    JsStorageConnector::from_test_connector(Box::new(HandleConnector(handle)))
}

struct HandleConnector(JsValue);

#[async_trait::async_trait(?Send)]
impl StorageConnector for HandleConnector {
    async fn connect(&self) -> Result<Box<dyn Storage>, ConnectStorageError> {
        Ok(browser_storage(self.0.clone()))
    }
}

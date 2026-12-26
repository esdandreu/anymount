use crate::domain::StorageConnector;
use crate::drivers::{adapters::JsStorageConnector, browser::BrowserDriverApi};
use crate::storages::LocalStorage;
use wasm_bindgen::{JsValue, prelude::wasm_bindgen};

#[wasm_bindgen]
impl BrowserDriverApi {
    /// Creates a browser driver instance.
    #[wasm_bindgen(constructor)]
    pub fn new() -> Self {
        Self::with_directory_connector(directory_connector)
    }
}

#[wasm_bindgen]
impl JsStorageConnector {
    /// Creates a connector from tagged storage JSON and a stable record identity.
    ///
    /// # Errors
    ///
    /// Returns `SetupError` for missing or invalid input.
    #[wasm_bindgen(constructor)]
    pub fn new(config_json: &str, identity: String) -> Result<Self, JsValue> {
        Self::with_directory_connector(
            config_json,
            identity,
            directory_connector,
        )
    }
}

fn directory_connector(handle: JsValue) -> Box<dyn StorageConnector> {
    Box::new(LocalStorage::connector_from_directory_handle(handle))
}

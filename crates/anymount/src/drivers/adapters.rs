#[cfg(not(target_arch = "wasm32"))]
pub mod blocking_storage;
#[cfg(target_arch = "wasm32")]
mod js_storage_connector;
#[cfg(target_arch = "wasm32")]
pub use js_storage_connector::{JsFolderPicker, JsStorageConnector};

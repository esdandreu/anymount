#[cfg(any(target_os = "windows", feature = "fuse"))]
pub mod blocking_storage;
#[cfg(target_arch = "wasm32")]
mod js_storage;
#[cfg(not(target_arch = "wasm32"))]
#[path = "adapters/local/local_storage.rs"]
pub mod local;
pub mod oauth_runtime;

#[cfg(target_arch = "wasm32")]
pub use js_storage::{JsStorage, JsStorageConnector};

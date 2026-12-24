mod adapters;
mod get_default_driver_config;
mod init_driver;

#[cfg(target_arch = "wasm32")]
pub use adapters::js_storage::{JsStorage, JsStorageConnector};
pub use adapters::oauth_runtime;
pub use get_default_driver_config::{
    NoDefaultDriver, get_default_driver_config,
};
pub use init_driver::init_driver;
#[cfg(target_arch = "wasm32")]
pub mod browser;

#[cfg(target_os = "windows")]
pub mod windows;

#[cfg(feature = "fuse")]
pub mod fuse;

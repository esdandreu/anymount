mod get_default_driver_config;
mod init_driver;

#[cfg(not(target_arch = "wasm32"))]
pub mod native_signal;
#[cfg(not(target_arch = "wasm32"))]
pub mod native_storage;
pub use get_default_driver_config::{
    NoDefaultDriver, get_default_driver_config,
};
pub use init_driver::{
    DefaultDriverConfig, DriverAdapter, DriverInitError, DriverProvider,
    OpenConnector, OpenedConnector, OwnershipGuard, init_driver, with_guard,
};

#[cfg(target_arch = "wasm32")]
pub mod browser;

#[cfg(target_os = "windows")]
pub mod windows;

#[cfg(feature = "fuse")]
pub mod fuse;

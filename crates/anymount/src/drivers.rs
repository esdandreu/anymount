mod get_default_driver_config;
mod init_driver;
pub mod oauth;

pub use get_default_driver_config::{
    NoDefaultDriver, get_default_driver_config,
};
pub use init_driver::init_driver;

pub const SAVED_MOUNT_REQUIRES_OWNERSHIP: bool = !cfg!(target_arch = "wasm32");

#[cfg(target_arch = "wasm32")]
pub mod browser;

#[cfg(target_os = "windows")]
pub mod windows;

#[cfg(feature = "fuse")]
pub mod fuse;

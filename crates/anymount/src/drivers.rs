#[cfg(any(target_os = "windows", feature = "fuse"))]
mod adapters;
mod get_default_driver_config;
mod init_driver;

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

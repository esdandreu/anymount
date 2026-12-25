pub mod onedrive;

#[cfg(not(target_arch = "wasm32"))]
pub use crate::drivers::adapters::local;

#[cfg(not(target_arch = "wasm32"))]
pub use local::{LocalDirEntry, LocalStorage};
pub use onedrive::{
    OneDriveConfig, OneDriveConnector, OneDriveDirEntry, OneDriveStorage,
};

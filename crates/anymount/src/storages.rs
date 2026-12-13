mod started_authorization;
mod storage_adapter;

pub use started_authorization::{AuthStorageError, StartedAuthorization};
pub use storage_adapter::{
    StorageAdapter, StorageProvider, create_connector, start_authorization,
};

#[cfg(not(target_arch = "wasm32"))]
pub mod local;
#[cfg(not(target_arch = "wasm32"))]
pub mod onedrive;

#[cfg(not(target_arch = "wasm32"))]
pub use local::{LocalDirEntry, LocalStorage};
#[cfg(not(target_arch = "wasm32"))]
pub use onedrive::{OneDriveConfig, OneDriveDirEntry, OneDriveStorage};

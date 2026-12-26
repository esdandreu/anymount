pub mod local;
pub mod onedrive;

pub use local::LocalStorage;
pub use onedrive::{
    OneDriveConfig, OneDriveConnector, OneDriveDirEntry, OneDriveStorage,
};

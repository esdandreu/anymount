mod local;
mod onedrive;
mod write_protected_storage;

pub use local::LocalStorage;
pub use onedrive::OneDriveStorage;
pub use write_protected_storage::WriteProtectedStorage;

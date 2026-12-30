mod google_drive;
mod local;
mod onedrive;

pub use google_drive::GoogleDriveStorage;
pub use local::LocalStorage;
pub use onedrive::OneDriveStorage;

#[cfg(not(target_arch = "wasm32"))]
mod local;
mod onedrive;

#[cfg(not(target_arch = "wasm32"))]
pub use local::LocalStorage;
pub use onedrive::OneDriveStorage;

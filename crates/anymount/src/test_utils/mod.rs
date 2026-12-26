#[cfg(target_arch = "wasm32")]
mod browser_storage;
mod create_sparse_file;
pub mod mocks;

#[cfg(target_arch = "wasm32")]
pub use browser_storage::{
    browser_connector, browser_storage, mock_directory_handle_store,
};
pub use create_sparse_file::create_sparse_file;

#[cfg(target_arch = "wasm32")]
mod browser_storage;
mod create_sparse_file;
#[cfg(target_arch = "wasm32")]
mod mock_directory_handle_store;
pub mod mocks;

pub use create_sparse_file::create_sparse_file;
#[cfg(target_arch = "wasm32")]
pub use mock_directory_handle_store::mock_directory_handle_store;

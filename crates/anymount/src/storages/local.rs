#[cfg(target_arch = "wasm32")]
mod browser_local_driver;
#[cfg(not(target_arch = "wasm32"))]
mod native_local_driver;

#[cfg(target_arch = "wasm32")]
pub use browser_local_driver::BrowserStorageConfig;
#[cfg(not(target_arch = "wasm32"))]
pub use native_local_driver::{DEFAULT_LOCAL_CHUNK_SIZE, LocalDirEntry};

#[cfg(target_arch = "wasm32")]
use crate::domain::StorageAccess;
#[cfg(target_arch = "wasm32")]
use browser_local_driver::BrowserLocalDriver as LocalDriver;
#[cfg(not(target_arch = "wasm32"))]
use native_local_driver::NativeLocalDriver as LocalDriver;

use crate::domain::{
    DirStream, ReadDirError, ReadFileAtError, StartWriteFileError, Storage,
    StoragePath, WriteFileSession,
};
use futures::io::AsyncWrite;
use std::ops::Range;

/// Provides storage rooted at a local directory.
#[derive(Clone)]
pub struct LocalStorage {
    driver: LocalDriver,
}

impl std::fmt::Debug for LocalStorage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalStorage").finish_non_exhaustive()
    }
}

#[cfg(target_arch = "wasm32")]
impl LocalStorage {
    /// Uses an existing browser-authorized directory handle.
    pub fn from_directory_handle(handle: wasm_bindgen::JsValue) -> Self {
        Self {
            driver: LocalDriver::new(handle),
        }
    }
}

#[async_trait::async_trait(?Send)]
impl Storage for LocalStorage {
    #[cfg(target_arch = "wasm32")]
    fn access(&self) -> Option<&dyn StorageAccess> {
        Some(&self.driver)
    }

    async fn read_dir(
        &self,
        path: StoragePath,
    ) -> Result<DirStream, ReadDirError> {
        self.driver.read_dir(path).await
    }

    async fn read_file_at(
        &self,
        path: StoragePath,
        writer: &mut (dyn AsyncWrite + Unpin),
        range: Range<u64>,
    ) -> Result<u64, ReadFileAtError> {
        self.driver.read_file_at(path, writer, range).await
    }

    async fn start_write_file(
        &self,
        path: StoragePath,
    ) -> Result<Box<dyn WriteFileSession + '_>, StartWriteFileError> {
        self.driver.start_write_file(path).await
    }
}

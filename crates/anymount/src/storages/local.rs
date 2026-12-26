#[cfg(target_arch = "wasm32")]
mod browser_file_system;
#[cfg(not(target_arch = "wasm32"))]
mod native_file_system;

#[cfg(target_arch = "wasm32")]
pub use browser_file_system::BrowserStorageConfig;
#[cfg(not(target_arch = "wasm32"))]
pub use native_file_system::DEFAULT_LOCAL_CHUNK_SIZE;

#[cfg(target_arch = "wasm32")]
use browser_file_system::BrowserFileSystem as PlatformFileSystem;
#[cfg(not(target_arch = "wasm32"))]
use native_file_system::NativeFileSystem as PlatformFileSystem;

use crate::domain::{
    DirEntry, DirStream, ReadDirError, ReadFileAtError, StartWriteFileError,
    Storage, StorageAccess, StoragePath, WriteFileSession,
};
use futures::io::AsyncWrite;
use std::ops::Range;
use std::time::SystemTime;

trait LocalFileSystem {
    fn access(&self) -> Option<&dyn StorageAccess> {
        None
    }

    async fn read_dir(
        &self,
        path: StoragePath,
    ) -> Result<DirStream, ReadDirError>;

    async fn read_file_at(
        &self,
        path: StoragePath,
        writer: &mut (dyn AsyncWrite + Unpin),
        range: Range<u64>,
    ) -> Result<u64, ReadFileAtError>;

    async fn start_write_file(
        &self,
        path: StoragePath,
    ) -> Result<Box<dyn WriteFileSession + '_>, StartWriteFileError>;
}

struct LocalDirEntry {
    file_name: String,
    is_dir: bool,
    size: Option<u64>,
    accessed: Option<SystemTime>,
}

impl DirEntry for LocalDirEntry {
    fn file_name(&self) -> String {
        self.file_name.clone()
    }

    fn is_dir(&self) -> bool {
        self.is_dir
    }

    fn size(&self) -> Option<u64> {
        self.size
    }

    fn accessed(&self) -> Option<SystemTime> {
        self.accessed
    }
}

/// Provides storage rooted at a local directory.
#[derive(Clone)]
pub struct LocalStorage {
    file_system: PlatformFileSystem,
}

impl std::fmt::Debug for LocalStorage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalStorage").finish_non_exhaustive()
    }
}

#[async_trait::async_trait(?Send)]
impl Storage for LocalStorage {
    fn access(&self) -> Option<&dyn StorageAccess> {
        self.file_system.access()
    }

    async fn read_dir(
        &self,
        path: StoragePath,
    ) -> Result<DirStream, ReadDirError> {
        self.file_system.read_dir(path).await
    }

    async fn read_file_at(
        &self,
        path: StoragePath,
        writer: &mut (dyn AsyncWrite + Unpin),
        range: Range<u64>,
    ) -> Result<u64, ReadFileAtError> {
        self.file_system.read_file_at(path, writer, range).await
    }

    async fn start_write_file(
        &self,
        path: StoragePath,
    ) -> Result<Box<dyn WriteFileSession + '_>, StartWriteFileError> {
        self.file_system.start_write_file(path).await
    }
}

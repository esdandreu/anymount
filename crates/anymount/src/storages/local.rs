mod dir_entry;
#[cfg(target_arch = "wasm32")]
mod file_system_browser;
#[cfg(not(target_arch = "wasm32"))]
mod file_system_native;
#[cfg(target_arch = "wasm32")]
mod open_directory_handle;
mod parse_local_source;
mod storage_connector;
#[cfg(target_arch = "wasm32")]
mod write_session_browser;
#[cfg(not(target_arch = "wasm32"))]
mod write_session_native;

use dir_entry::LocalDirEntry;
#[cfg(target_arch = "wasm32")]
use file_system_browser::{FileSystem, connect_local};
#[cfg(not(target_arch = "wasm32"))]
use file_system_native::{FileSystem, connect_local};
use parse_local_source::parse_local_source;
use storage_connector::LocalStorageConnector;
#[cfg(target_arch = "wasm32")]
use write_session_browser::WriteSession;
#[cfg(not(target_arch = "wasm32"))]
use write_session_native::WriteSession;

use crate::domain::{
    DirStream, ReadDirError, ReadFileAtError, StartWriteFileError, Storage,
    StorageAccess, StorageConfig, StorageConnector, StoragePath,
    WriteFileSession,
};
use futures::io::AsyncWrite;
use serde::{Deserialize, Serialize};
use std::ops::Range;

#[derive(Clone, Deserialize, Serialize)]
struct LocalStorageConfig {
    path: String,
}

#[typetag::serde(name = "local")]
impl StorageConfig for LocalStorageConfig {
    fn create_connector(&self, _identity: String) -> Box<dyn StorageConnector> {
        Box::new(LocalStorageConnector {
            path: self.path.clone(),
        })
    }

    fn kind(&self) -> &'static str {
        "local"
    }
}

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

/// Provides storage rooted at a local directory.
#[derive(Clone)]
pub struct LocalStorage {
    file_system: FileSystem,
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

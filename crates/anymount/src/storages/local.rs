#[cfg(target_arch = "wasm32")]
mod file_system_browser;
#[cfg(not(target_arch = "wasm32"))]
mod file_system_native;
#[cfg(target_arch = "wasm32")]
mod open_directory_handle;
mod parse_path;
#[cfg(target_arch = "wasm32")]
mod write_session_browser;
#[cfg(not(target_arch = "wasm32"))]
mod write_session_native;

#[cfg(target_arch = "wasm32")]
use file_system_browser::{FileSystem, connect_local};
#[cfg(not(target_arch = "wasm32"))]
use file_system_native::{FileSystem, connect_local};
use parse_path::parse_path;
#[cfg(target_arch = "wasm32")]
use write_session_browser::WriteSession;
#[cfg(not(target_arch = "wasm32"))]
use write_session_native::WriteSession;

use crate::domain::{
    ConnectStorageError, ConnectorContext, DirEntry, DirStream, ReadDirError,
    ReadFileAtError, StartWriteFileError, Storage, StorageAccess,
    StorageConfig, StorageConnector, StorageField, StorageKind, StoragePath,
    WriteFileSession,
};
use futures::io::AsyncWrite;
use serde::{Deserialize, Serialize};
use std::ops::Range;
use std::time::SystemTime;

#[derive(Clone, Deserialize, Serialize)]
struct LocalStorageConfig {
    path: String,
}

impl LocalStorageConfig {
    const KIND: StorageKind = StorageKind::new::<Self>(
        "local",
        Some(&[StorageField::Directory {
            key: "path",
            label: "Folder",
        }]),
    );
}

inventory::submit! { LocalStorageConfig::KIND }

impl StorageConfig for LocalStorageConfig {
    fn kind(&self) -> &'static str {
        Self::KIND.kind()
    }

    fn create_connector(
        &self,
        _identity: String,
        _context: &ConnectorContext,
    ) -> Result<Box<dyn StorageConnector>, ConnectStorageError> {
        Ok(Box::new(LocalStorageConnector {
            path: self.path.clone(),
        }))
    }
}

struct LocalStorageConnector {
    path: String,
}

#[async_trait::async_trait(?Send)]
impl StorageConnector for LocalStorageConnector {
    async fn connect(&self) -> Result<Box<dyn Storage>, ConnectStorageError> {
        connect_local(&self.path).await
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

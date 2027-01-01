#[cfg(target_arch = "wasm32")]
mod file_system_browser;
#[cfg(not(target_arch = "wasm32"))]
mod file_system_native;
mod local_folder_picker;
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
use local_folder_picker::LocalFolderPicker;
use parse_path::parse_path;
#[cfg(target_arch = "wasm32")]
use write_session_browser::WriteSession;
#[cfg(not(target_arch = "wasm32"))]
use write_session_native::WriteSession;

use crate::domain::{
    AuthorizationError, ConnectStorageError, DirEntry, DirStream, FolderPicker,
    ReadDirError, ReadFileAtError, StartWriteFileError, Storage, StorageAccess,
    StorageConfig, StorageConnector, StorageField, StorageKind, StoragePath,
    WriteFileSession,
};
use futures::io::AsyncWrite;
use serde::{Deserialize, Serialize};
use std::ops::Range;
use std::path::PathBuf;
use std::time::SystemTime;

#[derive(Clone, Deserialize, Serialize)]
struct LocalStorageConfig {
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    directory: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    read_only: bool,
}

impl LocalStorageConfig {
    const KIND: StorageKind = StorageKind::new::<Self>(
        "local",
        Some(&[StorageField::Directory {
            key: "path",
            label: "Folder",
        }]),
    );

    async fn open(&self) -> Result<LocalStorage, ConnectStorageError> {
        let directory = self
            .directory
            .as_deref()
            .map(folder_path)
            .transpose()
            .map_err(|error| ConnectStorageError::Failed {
                kind: Self::KIND.kind(),
                message: error.to_string(),
            })?
            .unwrap_or_else(StoragePath::root);
        connect_local(&self.path, directory, self.read_only).await
    }
}

fn folder_component(name: &str) -> bool {
    !matches!(name, "" | "." | "..") && !name.contains(['/', '\\', '\0'])
}

fn folder_path(value: &str) -> Result<StoragePath, AuthorizationError> {
    if !value.split('/').all(folder_component) {
        return Err(AuthorizationError::Setup);
    }
    StoragePath::try_from(PathBuf::from(value))
        .map_err(|_| AuthorizationError::Setup)
}

inventory::submit! { LocalStorageConfig::KIND }

impl StorageConfig for LocalStorageConfig {
    fn kind(&self) -> &'static str {
        Self::KIND.kind()
    }

    fn create_connector(
        &self,
        _identity: String,
    ) -> Result<Box<dyn StorageConnector>, ConnectStorageError> {
        Ok(Box::new(LocalStorageConnector(self.clone())))
    }

    fn create_folder_picker(
        self: Box<Self>,
        _identity: String,
    ) -> Result<Option<Box<dyn FolderPicker>>, AuthorizationError> {
        if parse_path(&self.path).is_none() {
            return Err(AuthorizationError::Setup);
        }
        if let Some(directory) = &self.directory {
            folder_path(directory)?;
        }
        Ok(Some(Box::new(LocalFolderPicker::new(*self))))
    }
}

struct LocalStorageConnector(LocalStorageConfig);

#[async_trait::async_trait(?Send)]
impl StorageConnector for LocalStorageConnector {
    async fn connect(&self) -> Result<Box<dyn Storage>, ConnectStorageError> {
        Ok(Box::new(self.0.open().await?))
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

    async fn create_directory(
        &self,
        path: StoragePath,
    ) -> Result<(), AuthorizationError>;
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
    read_only: bool,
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
        if self.read_only {
            return Err(StartWriteFileError::PermissionDenied);
        }
        self.file_system.start_write_file(path).await
    }
}

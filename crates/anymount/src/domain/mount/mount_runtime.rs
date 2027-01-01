use crate::domain::{
    AccessMode, Authorization, ConnectStorageError, DirStream, ReadDirError,
    ReadFileAtError, StartWriteFileError, Storage, StorageAccess,
    StorageAccessError, StorageConnector, StoragePath, WriteFileSession,
};
use async_trait::async_trait;
use futures::io::AsyncWrite;
use std::{fmt, ops::Range};

/// Applies mount policy to storage opened by a live provider connector.
pub struct MountRuntime {
    connector: Box<dyn StorageConnector>,
    mode: AccessMode,
}

impl MountRuntime {
    /// Combines an already created connector with the mount's access mode.
    pub fn new(connector: Box<dyn StorageConnector>, mode: AccessMode) -> Self {
        Self { connector, mode }
    }

    /// Returns the access mode to use when requesting authorization.
    pub fn access_mode(&self) -> AccessMode {
        self.mode
    }

    /// Exposes sign-in on the same connector used to open storage.
    pub fn authorization(&self) -> Option<&dyn Authorization> {
        self.connector.authorization()
    }

    /// Opens storage subject to the mount's access policy.
    ///
    /// # Errors
    ///
    /// Returns an error if the provider cannot open storage.
    pub async fn connect(
        &self,
    ) -> Result<Box<dyn Storage>, ConnectStorageError> {
        let storage = self.connector.connect().await?;
        Ok(match self.mode {
            AccessMode::Read => Box::new(ReadOnlyStorage(storage)),
            AccessMode::ReadWrite => storage,
        })
    }
}

impl fmt::Debug for MountRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MountRuntime")
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

struct ReadOnlyStorage(Box<dyn Storage>);

#[async_trait(?Send)]
impl Storage for ReadOnlyStorage {
    fn access(&self) -> Option<&dyn StorageAccess> {
        self.0.access().map(|_| self as &dyn StorageAccess)
    }

    async fn read_dir(
        &self,
        path: StoragePath,
    ) -> Result<DirStream, ReadDirError> {
        self.0.read_dir(path).await
    }

    async fn read_file_at(
        &self,
        path: StoragePath,
        writer: &mut (dyn AsyncWrite + Unpin),
        range: Range<u64>,
    ) -> Result<u64, ReadFileAtError> {
        self.0.read_file_at(path, writer, range).await
    }

    async fn start_write_file(
        &self,
        _path: StoragePath,
    ) -> Result<Box<dyn WriteFileSession + '_>, StartWriteFileError> {
        Err(StartWriteFileError::ReadOnly)
    }
}

#[async_trait(?Send)]
impl StorageAccess for ReadOnlyStorage {
    async fn check(
        &self,
        _mode: AccessMode,
        request_permission: bool,
    ) -> Result<bool, StorageAccessError> {
        match self.0.access() {
            Some(access) => {
                access.check(AccessMode::Read, request_permission).await
            }
            None => Ok(true),
        }
    }
}

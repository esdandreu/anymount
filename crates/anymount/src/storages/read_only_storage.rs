use crate::domain::{
    AccessMode, DirStream, ReadDirError, ReadFileAtError, StartWriteFileError,
    Storage, StorageAccess, StorageAccessError, StoragePath, WriteFileSession,
};
use async_trait::async_trait;
use futures::io::AsyncWrite;
use std::{fmt, ops::Range};

/// Restricts another storage to read access.
pub struct ReadOnlyStorage(Box<dyn Storage>);

impl ReadOnlyStorage {
    /// Wraps storage in read-only mode and passes writable storage through.
    pub fn restrict_access(
        storage: Box<dyn Storage>,
        mode: AccessMode,
    ) -> Box<dyn Storage> {
        match mode {
            AccessMode::Read => Box::new(Self(storage)),
            AccessMode::ReadWrite => storage,
        }
    }
}

impl fmt::Debug for ReadOnlyStorage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadOnlyStorage").finish_non_exhaustive()
    }
}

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

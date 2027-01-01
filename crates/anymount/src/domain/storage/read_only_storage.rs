use super::{
    AccessMode, DirStream, ReadDirError, ReadFileAtError, StartWriteFileError,
    Storage, StorageAccess, StorageAccessError, StoragePath, WriteFileSession,
};
use async_trait::async_trait;
use futures::io::AsyncWrite;
use std::ops::Range;

impl dyn Storage {
    /// Caps permission checks and rejects writes in read-only mode.
    pub fn restrict_access(self: Box<Self>, mode: AccessMode) -> Box<Self> {
        match mode {
            AccessMode::Read => Box::new(ReadOnlyStorage(self)),
            AccessMode::ReadWrite => self,
        }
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

mod access_mode;
mod path;
mod read_only_storage;
mod write_file_session;

pub use access_mode::AccessMode;
pub use path::{InvalidStoragePath, StoragePath};
#[doc(inline)]
pub use write_file_session::{WriteFileError, WriteFileSession};

use std::{
    io::{self, ErrorKind},
    ops::Range,
    pin::Pin,
};

use futures::{Stream, io::AsyncWrite};

use async_trait::async_trait;

use super::{Authorization, AuthorizationError, DirEntry};

/// Opens storage handles that share a record's live provider state.
///
/// A connector can keep state on the thread that creates it.
///
/// ```
/// use anymount::domain::{ConnectStorageError, Storage, StorageConnector};
/// use std::rc::Rc;
///
/// struct LocalConnector(Rc<str>);
///
/// #[async_trait::async_trait(?Send)]
/// impl StorageConnector for LocalConnector {
///     async fn connect(&self) -> Result<Box<dyn Storage>, ConnectStorageError> {
///         Err(ConnectStorageError::Failed {
///             kind: "local",
///             message: self.0.to_string(),
///         })
///     }
/// }
///
/// let _: Box<dyn StorageConnector> = Box::new(LocalConnector("offline".into()));
/// ```
#[async_trait(?Send)]
pub trait StorageConnector {
    /// Exposes sign-in before connecting, when supported by the provider.
    fn authorization(&self) -> Option<&dyn Authorization> {
        None
    }

    /// Opens a storage connection.
    ///
    /// # Errors
    ///
    /// Returns a provider error if storage cannot be opened.
    async fn connect(&self) -> Result<Box<dyn Storage>, ConnectStorageError>;
}

#[derive(Debug, thiserror::Error)]
pub enum ConnectStorageError {
    #[error("{kind} storage is not authenticated")]
    NotAuthenticated { kind: &'static str },

    #[error("missing input for {kind} storage: {input}")]
    MissingInput {
        kind: &'static str,
        input: &'static str,
    },

    #[error("failed to connect {kind} storage: {message}")]
    Failed { kind: &'static str, message: String },
}

/// Maximum chunk size in bytes for range reads.
pub const MAX_READ_FILE_AT_RANGE_SIZE: usize = 65536;

pub type DirStream =
    Pin<Box<dyn Stream<Item = Result<Box<dyn DirEntry>, ReadDirError>>>>;

/// Checks permission to access the storage root.
#[async_trait(?Send)]
pub trait StorageAccess {
    /// Checks the requested access mode, optionally prompting the user.
    ///
    /// # Errors
    ///
    /// Returns an error if permission cannot be checked or requested.
    async fn check(
        &self,
        mode: AccessMode,
        request_permission: bool,
    ) -> Result<bool, StorageAccessError>;
}

/// Permission checking or requesting failed.
#[derive(Debug, thiserror::Error)]
pub enum StorageAccessError {
    #[error("storage permission denied")]
    PermissionDenied,
    #[error("storage operation failed: {message}")]
    Failed { message: String },
}

#[async_trait(?Send)]
pub trait Storage {
    /// Exposes root permission checks when supported by the provider.
    fn access(&self) -> Option<&dyn StorageAccess> {
        None
    }

    async fn read_dir(
        &self,
        _path: StoragePath,
    ) -> Result<DirStream, ReadDirError> {
        Err(ReadDirError::NotSupported)
    }
    /// Copies a source range sequentially into the sink's current position.
    ///
    /// Returns the number of bytes copied, which may be shorter at EOF.
    /// Source offsets do not reposition the sink. Partial writes and
    /// backpressure are awaited. The sink and future need not be `Send`.
    /// This operation never flushes, closes, finishes, or aborts the sink.
    ///
    /// # Errors
    ///
    /// Returns source access or range errors, or [`ReadFileAtError::Write`]
    /// if the sink fails or cannot make progress.
    async fn read_file_at(
        &self,
        _path: StoragePath,
        _writer: &mut (dyn AsyncWrite + Unpin),
        _range: Range<u64>,
    ) -> Result<u64, ReadFileAtError> {
        Err(ReadFileAtError::NotSupported)
    }
    /// Starts a streaming replacement for a file.
    ///
    /// The session may borrow this storage and need not be `Send`. Writes and
    /// flushes do not commit; callers must finish or explicitly abort it.
    ///
    /// # Errors
    ///
    /// Returns an error if writing is unsupported or the session cannot start.
    async fn start_write_file(
        &self,
        _path: StoragePath,
    ) -> Result<Box<dyn WriteFileSession + '_>, StartWriteFileError> {
        Err(StartWriteFileError::NotSupported)
    }
}

#[async_trait(?Send)]
impl<T: Storage + ?Sized> Storage for Box<T> {
    fn access(&self) -> Option<&dyn StorageAccess> {
        (**self).access()
    }

    async fn read_dir(
        &self,
        path: StoragePath,
    ) -> Result<DirStream, ReadDirError> {
        (**self).read_dir(path).await
    }
    async fn read_file_at(
        &self,
        path: StoragePath,
        writer: &mut (dyn AsyncWrite + Unpin),
        range: Range<u64>,
    ) -> Result<u64, ReadFileAtError> {
        (**self).read_file_at(path, writer, range).await
    }
    async fn start_write_file(
        &self,
        path: StoragePath,
    ) -> Result<Box<dyn WriteFileSession + '_>, StartWriteFileError> {
        (**self).start_write_file(path).await
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ReadDirError {
    #[error("invalid storage path")]
    InvalidPath(#[from] InvalidStoragePath),

    #[error("storage does not support listing a directory")]
    NotSupported,

    #[error("directory not found")]
    NotFound,

    #[error("path is not a directory")]
    NotADirectory,

    #[error("permission denied")]
    PermissionDenied,

    #[error("storage is disconnected")]
    Disconnected,

    #[error("storage is unavailable: {message}")]
    Unavailable { message: String },

    #[error(transparent)]
    Authorization(#[from] AuthorizationError),

    #[error("failed to list directory: {message}")]
    Unknown { message: String },
}

impl From<io::Error> for ReadDirError {
    fn from(source: io::Error) -> Self {
        match source.kind() {
            ErrorKind::NotFound => Self::NotFound,
            ErrorKind::PermissionDenied => Self::PermissionDenied,
            ErrorKind::NotADirectory => Self::NotADirectory,
            _ => Self::Unknown {
                message: source.to_string(),
            },
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ReadFileAtError {
    #[error("invalid storage path")]
    InvalidPath(#[from] InvalidStoragePath),

    #[error("storage does not support reading a file")]
    NotSupported,

    #[error("file not found")]
    NotFound,

    #[error("path is not a file")]
    NotAFile,

    #[error("permission denied")]
    PermissionDenied,

    #[error("storage is disconnected")]
    Disconnected,

    #[error("range extends beyond end of file")]
    RangeNotSatisfiable,

    #[error("storage is unavailable: {message}")]
    Unavailable { message: String },

    #[error("failed to write content")]
    Write(#[source] io::Error),

    #[error(transparent)]
    Authorization(#[from] AuthorizationError),

    #[error("failed to read file: {message}")]
    Unknown { message: String },
}

/// A failure to start a file write session.
#[derive(Debug, thiserror::Error)]
pub enum StartWriteFileError {
    #[error("storage operation is not supported")]
    NotSupported,
    #[error("storage entry not found")]
    NotFound,
    #[error("path is not a directory")]
    NotADirectory,
    #[error("path is not a file")]
    NotAFile,
    #[error("storage permission denied")]
    PermissionDenied,
    #[error("mount is read-only")]
    ReadOnly,
    #[error("storage is disconnected")]
    Disconnected,
    #[error("storage is unavailable: {message}")]
    Unavailable { message: String },
    #[error("storage operation failed: {message}")]
    Failed { message: String },
}

impl From<io::Error> for ReadFileAtError {
    fn from(source: io::Error) -> Self {
        match source.kind() {
            ErrorKind::NotFound => Self::NotFound,
            ErrorKind::PermissionDenied => Self::PermissionDenied,
            ErrorKind::IsADirectory => Self::NotAFile,
            ErrorKind::UnexpectedEof => Self::RangeNotSatisfiable,
            _ => Self::Unknown {
                message: source.to_string(),
            },
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::test_utils::mocks::NoOpStorage;

    #[tokio::test(flavor = "current_thread")]
    async fn writes_are_unsupported_by_default() {
        let storage: Box<dyn Storage> = Box::new(NoOpStorage);
        assert!(matches!(
            storage.start_write_file(StoragePath::root()).await,
            Err(StartWriteFileError::NotSupported)
        ));
    }
}

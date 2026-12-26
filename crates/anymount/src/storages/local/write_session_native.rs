#[path = "file_permissions/preserve.rs"]
mod file_permissions;

use crate::domain::{
    StartWriteFileError, StoragePath, WriteFileError, WriteFileSession,
};
use cap_fs_ext::{FollowSymlinks, MetadataExt, OpenOptionsFollowExt};
use cap_std::fs::{Dir, Metadata};
use cap_tempfile::TempDir;
use futures::io::{AsyncWrite, AsyncWriteExt};
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, ErrorKind},
    path::Path,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};
use tokio::{fs::File as AsyncFile, task::JoinHandle};
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

const STAGED_FILE: &str = "content";

impl WriteSession {
    /// Stages a file replacement under a native directory capability.
    ///
    /// # Errors
    ///
    /// Returns an error if the target or staging file cannot be opened.
    pub async fn start(
        root: Result<&Arc<Dir>, io::Error>,
        path: StoragePath,
    ) -> Result<Self, StartWriteFileError> {
        let root = root.map_err(start_error)?.clone();
        let (root, path, dir, parent_metadata, file) =
            tokio::task::spawn_blocking(move || {
                let (parent, name) = target_path(&path)?;
                let parent = root.open_dir(parent)?;
                let parent_metadata = parent.dir_metadata()?;
                target_file(&parent, name)?;
                let dir = TempDir::new_in(&parent)?;
                #[cfg(unix)]
                {
                    use cap_std::fs::PermissionsExt;
                    dir.set_permissions(
                        ".",
                        cap_std::fs::Permissions::from_mode(0o700),
                    )?;
                }
                let file = dir
                    .open_with(
                        STAGED_FILE,
                        &file_permissions::staging_options(),
                    )?
                    .into_std();
                file_permissions::prepare_staging(&file)?;
                Ok::<_, io::Error>((root, path, dir, parent_metadata, file))
            })
            .await
            .map_err(|error| start_error(io::Error::other(error)))?
            .map_err(start_error)?;
        let file = AsyncFile::from_std(file);
        Ok(Self {
            staging: Some(Staging {
                root,
                path,
                parent_metadata,
                dir,
                file: file.compat_write(),
            }),
            state: State::Open,
            failure: None,
        })
    }
}

fn target_path(path: &StoragePath) -> io::Result<(&Path, &OsStr)> {
    let path = path.as_path();
    #[cfg(windows)]
    if path
        .iter()
        .any(|part| part.as_encoded_bytes().contains(&b':'))
    {
        return Err(ErrorKind::IsADirectory.into());
    }
    let name = path.file_name().ok_or(ErrorKind::IsADirectory)?;
    let parent = path.parent().filter(|path| !path.as_os_str().is_empty());
    Ok((parent.unwrap_or(Path::new(".")), name))
}

fn target_file(dir: &Dir, name: &OsStr) -> io::Result<Option<File>> {
    match dir.symlink_metadata(name) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(metadata) if metadata.is_symlink() => {
            return Err(ErrorKind::PermissionDenied.into());
        }
        Ok(_) => return Err(ErrorKind::IsADirectory.into()),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    let mut options = file_permissions::target_options();
    options.follow(FollowSymlinks::No);
    let file = dir.open_with(name, &options)?.into_std();
    if !file.metadata()?.is_file() {
        return Err(ErrorKind::IsADirectory.into());
    }
    Ok(Some(file))
}

struct Staging {
    root: Arc<Dir>,
    path: StoragePath,
    parent_metadata: Metadata,
    file: Compat<AsyncFile>,
    dir: TempDir,
}

impl Staging {
    async fn finalize(
        self,
        operation: Operation,
    ) -> Result<(), WriteFileError> {
        let Self {
            root,
            path,
            parent_metadata,
            file,
            dir,
        } = self;
        let file = file.into_inner().into_std().await;
        tokio::task::spawn_blocking(move || match operation {
            Operation::Commit => {
                let (parent, name) = target_path(&path)?;
                let parent = root.open_dir(parent)?;
                let current = parent.dir_metadata()?;
                if current.dev() != parent_metadata.dev()
                    || current.ino() != parent_metadata.ino()
                {
                    return Err(io::Error::new(
                        ErrorKind::PermissionDenied,
                        "destination directory changed",
                    ));
                }
                if let Some(target) = target_file(&parent, name)? {
                    file_permissions::preserve(&target, &file)?;
                }
                file.sync_all()?;
                file_permissions::publish(
                    file,
                    &dir,
                    STAGED_FILE,
                    &parent,
                    name,
                )
            }
            Operation::Abort => {
                drop(file);
                dir.close()
            }
        })
        .await
        .map_err(|error| write_error(io::Error::other(error)))?
        .map_err(write_error)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Operation {
    Commit,
    Abort,
}

enum State {
    Open,
    Sealed,
    Finalizing(Operation, JoinHandle<Result<(), WriteFileError>>),
    Done(Operation, Result<(), WriteFileError>),
}

pub struct WriteSession {
    staging: Option<Staging>,
    state: State,
    failure: Option<WriteFileError>,
}

impl WriteSession {
    fn latch<T>(&mut self, result: io::Result<T>) -> io::Result<T> {
        result.map_err(|error| {
            let error = write_error(error);
            self.failure = Some(error.clone());
            error.into()
        })
    }

    async fn finalize(
        &mut self,
        operation: Operation,
    ) -> Result<(), WriteFileError> {
        if matches!(self.state, State::Open | State::Sealed) {
            if operation == Operation::Commit {
                self.close().await.map_err(WriteFileError::from)?;
            }
            let staging =
                self.staging.take().expect("open session has a staged file");
            self.state = State::Finalizing(
                operation,
                tokio::spawn(staging.finalize(operation)),
            );
        }
        let result = match &mut self.state {
            State::Finalizing(active, work) if *active == operation => work
                .await
                .map_err(|error| write_error(io::Error::other(error)))
                .and_then(|result| result),
            State::Done(active, result) if *active == operation => {
                return result.clone();
            }
            _ => return Err(closed()),
        };
        self.state = State::Done(operation, result.clone());
        result
    }
}

impl AsyncWrite for WriteSession {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        input: &[u8],
    ) -> Poll<io::Result<usize>> {
        if let Some(error) = &self.failure {
            return Poll::Ready(Err(error.clone().into()));
        }
        if !matches!(self.state, State::Open) {
            return Poll::Ready(Err(closed().into()));
        }
        let staging = self
            .staging
            .as_mut()
            .expect("open session has a staged file");
        let result = std::task::ready!(
            Pin::new(&mut staging.file).poll_write(cx, input)
        );
        Poll::Ready(self.latch(result))
    }

    fn poll_flush(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<io::Result<()>> {
        if let Some(error) = &self.failure {
            return Poll::Ready(Err(error.clone().into()));
        }
        if let State::Done(Operation::Commit, result) = &self.state {
            return Poll::Ready(result.clone().map_err(Into::into));
        }
        let Some(staging) = &mut self.staging else {
            return Poll::Ready(Err(closed().into()));
        };
        let result =
            std::task::ready!(Pin::new(&mut staging.file).poll_flush(cx));
        Poll::Ready(self.latch(result))
    }

    fn poll_close(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<io::Result<()>> {
        if matches!(self.state, State::Open) {
            self.state = State::Sealed;
        }
        self.poll_flush(cx)
    }
}

#[async_trait::async_trait(?Send)]
impl WriteFileSession for WriteSession {
    async fn finish(&mut self) -> Result<(), WriteFileError> {
        self.finalize(Operation::Commit).await
    }

    async fn abort(&mut self) -> Result<(), WriteFileError> {
        self.finalize(Operation::Abort).await
    }
}

fn closed() -> WriteFileError {
    WriteFileError::Failed {
        message: "write session is not open".into(),
    }
}

fn start_error(error: io::Error) -> StartWriteFileError {
    match error.kind() {
        ErrorKind::NotFound => StartWriteFileError::NotFound,
        ErrorKind::NotADirectory => StartWriteFileError::NotADirectory,
        ErrorKind::IsADirectory => StartWriteFileError::NotAFile,
        ErrorKind::PermissionDenied => StartWriteFileError::PermissionDenied,
        _ => StartWriteFileError::Failed {
            message: error.to_string(),
        },
    }
}

fn write_error(error: io::Error) -> WriteFileError {
    match error.kind() {
        ErrorKind::NotFound => WriteFileError::NotFound,
        ErrorKind::NotADirectory => WriteFileError::NotADirectory,
        ErrorKind::IsADirectory => WriteFileError::NotAFile,
        ErrorKind::PermissionDenied => WriteFileError::PermissionDenied,
        _ => WriteFileError::Failed {
            message: error.to_string(),
        },
    }
}

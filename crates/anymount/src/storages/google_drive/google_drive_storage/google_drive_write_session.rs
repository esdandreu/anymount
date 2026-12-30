use super::{
    CreatePath, Failure, GoogleDriveStorage, PendingCreates, file_url,
};
use crate::domain::{
    AuthorizationError, StartWriteFileError, StoragePath, WriteFileError,
    WriteFileSession,
};
use futures::{future::LocalBoxFuture, io::AsyncWrite};
use oauth2::http::{Method, header::CONTENT_TYPE};
use std::{
    collections::HashSet,
    io, mem,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

// shortcut: use Drive's 5 MB multipart limit; larger files need resumable
// uploads.
const MAX_WRITE_BYTES: usize = 5_000_000;

#[derive(serde::Serialize)]
struct Metadata<'a> {
    name: &'a str,
    parents: [&'a str; 1],
}

struct CreateReservation<'a> {
    pending: &'a PendingCreates,
    path: Arc<CreatePath>,
}

impl<'a> CreateReservation<'a> {
    fn claim(
        pending: &'a PendingCreates,
        parent: String,
        name: String,
    ) -> Result<Self, StartWriteFileError> {
        let path = Arc::new((parent, name));
        if !pending
            .0
            .lock()
            .expect("pending creates")
            .insert(path.clone())
        {
            return Err(StartWriteFileError::Failed {
                message:
                    "another write is already creating this Google Drive path"
                        .into(),
            });
        }
        Ok(Self { pending, path })
    }
}

impl Drop for CreateReservation<'_> {
    fn drop(&mut self) {
        self.pending
            .0
            .lock()
            .expect("pending creates")
            .remove(&self.path);
    }
}

enum Target<'a> {
    Create(CreateReservation<'a>),
    Replace(String),
}

enum State<'a> {
    Staging {
        target: Target<'a>,
        bytes: Vec<u8>,
        sealed: bool,
    },
    Failed(WriteFileError),
    Committing(LocalBoxFuture<'a, Result<(), WriteFileError>>),
    Completed(Result<(), WriteFileError>),
    Aborted,
}

/// Stages a Google Drive upload until explicitly finished.
pub struct GoogleDriveWriteSession<'a> {
    storage: &'a GoogleDriveStorage,
    state: State<'a>,
}

impl<'a> GoogleDriveWriteSession<'a> {
    /// Resolves the upload target without changing it.
    ///
    /// # Errors
    ///
    /// Returns an error if the parent is missing, the target cannot be written,
    /// the path is ambiguous, or the Drive lookup fails.
    pub async fn start(
        storage: &'a GoogleDriveStorage,
        path: StoragePath,
    ) -> Result<Box<dyn WriteFileSession + 'a>, StartWriteFileError> {
        let path = path.as_path();
        let (Some(name), Some(parent)) = (path.file_name(), path.parent())
        else {
            return Err(StartWriteFileError::NotAFile);
        };
        let name =
            name.to_str().ok_or_else(|| StartWriteFileError::Failed {
                message: "path is not UTF-8".into(),
            })?;
        let parent = storage.folder_id(parent).await.map_err(start_error)?;
        let target = match storage
            .find_child(&parent, name)
            .await
            .map_err(start_error)?
        {
            Some(file) if file.is_folder() => {
                return Err(StartWriteFileError::NotAFile);
            }
            Some(file) if file.is_workspace() => {
                return Err(StartWriteFileError::NotSupported);
            }
            Some(file) => Target::Replace(file.id),
            None => Target::Create(CreateReservation::claim(
                &storage.pending_creates,
                parent.into_owned(),
                name.into(),
            )?),
        };
        Ok(Box::new(Self {
            storage,
            state: State::Staging {
                target,
                bytes: Vec::new(),
                sealed: false,
            },
        }))
    }
}

impl AsyncWrite for GoogleDriveWriteSession<'_> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        input: &[u8],
    ) -> Poll<io::Result<usize>> {
        let bytes = match &mut self.state {
            State::Staging {
                bytes,
                sealed: false,
                ..
            } => bytes,
            State::Failed(error) => {
                return Poll::Ready(Err(error.clone().into()));
            }
            _ => return Poll::Ready(Err(closed().into())),
        };
        if input.len() > MAX_WRITE_BYTES - bytes.len() {
            let error = WriteFileError::Failed {
                message: "Google Drive writes are limited to 5,000,000 bytes"
                    .into(),
            };
            self.state = State::Failed(error.clone());
            return Poll::Ready(Err(error.into()));
        }
        let len = bytes.len() + input.len();
        if len > bytes.capacity() {
            let capacity = (2 * bytes.capacity()).max(len).min(MAX_WRITE_BYTES);
            bytes.reserve_exact(capacity - bytes.len());
        }
        bytes.extend_from_slice(input);
        Poll::Ready(Ok(input.len()))
    }

    fn poll_flush(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<io::Result<()>> {
        Poll::Ready(match &self.state {
            State::Staging { .. } | State::Completed(Ok(())) => Ok(()),
            State::Failed(error) | State::Completed(Err(error)) => {
                Err(error.clone().into())
            }
            _ => Err(closed().into()),
        })
    }

    fn poll_close(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<io::Result<()>> {
        if let State::Staging { sealed, .. } = &mut self.state {
            *sealed = true;
        }
        self.poll_flush(cx)
    }
}

#[async_trait::async_trait(?Send)]
impl WriteFileSession for GoogleDriveWriteSession<'_> {
    async fn finish(&mut self) -> Result<(), WriteFileError> {
        self.state = match mem::replace(&mut self.state, State::Aborted) {
            State::Staging { target, bytes, .. } => {
                State::Committing(Box::pin(upload(self.storage, target, bytes)))
            }
            state => state,
        };
        let result = match &mut self.state {
            State::Committing(upload) => upload.await,
            State::Completed(result) => return result.clone(),
            State::Failed(error) => return Err(error.clone()),
            _ => return Err(closed()),
        };
        self.state = State::Completed(result.clone());
        result
    }

    async fn abort(&mut self) -> Result<(), WriteFileError> {
        match self.state {
            State::Committing(_) | State::Completed(_) => Err(closed()),
            _ => {
                self.state = State::Aborted;
                Ok(())
            }
        }
    }
}

async fn upload(
    storage: &GoogleDriveStorage,
    target: Target<'_>,
    bytes: Vec<u8>,
) -> Result<(), WriteFileError> {
    let (method, mut url, upload_type, content_type, body) = match &target {
        Target::Create(reservation) => {
            let (parent, name) = reservation.path.as_ref();
            if storage
                .find_child(parent, name)
                .await
                .map_err(recheck_error)?
                .is_some()
            {
                return Err(WriteFileError::Failed {
                    message: "a Google Drive entry now exists at this path; reopen the write session".into(),
                });
            }
            let metadata = Metadata {
                name,
                parents: [parent],
            };
            let (content_type, body) = multipart(metadata, bytes)?;
            (
                Method::POST,
                storage.uploads.clone(),
                "multipart",
                content_type,
                body,
            )
        }
        Target::Replace(id) => (
            Method::PATCH,
            file_url(&storage.uploads, id),
            "media",
            "application/octet-stream".into(),
            bytes,
        ),
    };
    url.query_pairs_mut().append_pair("uploadType", upload_type);
    let request = storage
        .request(method, url)
        .header(CONTENT_TYPE, content_type)
        .body(body)
        .map_err(|_| WriteFileError::Failed {
            message: "invalid Google Drive upload request".into(),
        })?;
    let response = storage.http.request(request).await.map_err(|_| {
        WriteFileError::Unavailable {
            message: "Google Drive upload could not be confirmed".into(),
        }
    })?;
    match response.status().as_u16() {
        200..=299 => Ok(()),
        401 => Err(AuthorizationError::SignInRequired.into()),
        403 => Err(WriteFileError::PermissionDenied),
        404 => Err(WriteFileError::NotFound),
        status @ (429 | 500..=599) => Err(WriteFileError::Unavailable {
            message: format!(
                "Google Drive upload could not be confirmed (HTTP {status})"
            ),
        }),
        status => Err(WriteFileError::Failed {
            message: format!("Google Drive upload rejected (HTTP {status})"),
        }),
    }
}

fn multipart(
    metadata: Metadata<'_>,
    bytes: Vec<u8>,
) -> Result<(String, Vec<u8>), WriteFileError> {
    let metadata = serde_json::to_string(&metadata).map_err(|_| {
        WriteFileError::Failed {
            message: "could not encode Google Drive upload metadata".into(),
        }
    })?;
    let boundary = multipart_boundary(metadata.as_bytes(), &bytes);
    let mut body = format!(
        "--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n\
         {metadata}\r\n--{boundary}\r\nContent-Type: application/octet-stream\r\n\r\n"
    )
    .into_bytes();
    let end = format!("\r\n--{boundary}--\r\n");
    body.reserve_exact(bytes.len() + end.len());
    body.extend_from_slice(&bytes);
    body.extend_from_slice(end.as_bytes());
    Ok((format!("multipart/related; boundary={boundary}"), body))
}

fn multipart_boundary(metadata: &[u8], bytes: &[u8]) -> String {
    const PREFIX: &str = "anymount-gdrive-boundary-";
    let used: HashSet<_> = [metadata, bytes]
        .into_iter()
        .flat_map(|part| part.windows(PREFIX.len() + 8))
        .filter_map(|window| {
            let suffix = window.strip_prefix(PREFIX.as_bytes())?;
            u32::from_str_radix(std::str::from_utf8(suffix).ok()?, 16).ok()
        })
        .collect();
    let suffix = (0..=u32::MAX)
        .find(|suffix| !used.contains(suffix))
        .expect("bounded multipart parts cannot contain every suffix");
    format!("{PREFIX}{suffix:08x}")
}

fn start_error(error: Failure) -> StartWriteFileError {
    match error {
        Failure::Missing | Failure::Status(404) => {
            StartWriteFileError::NotFound
        }
        Failure::NotDirectory => StartWriteFileError::NotADirectory,
        Failure::Status(401 | 403) => StartWriteFileError::PermissionDenied,
        Failure::Unavailable | Failure::Status(429 | 500..=599) => {
            StartWriteFileError::Unavailable {
                message: error.to_string(),
            }
        }
        other => StartWriteFileError::Failed {
            message: other.to_string(),
        },
    }
}

fn recheck_error(error: Failure) -> WriteFileError {
    match error {
        Failure::Status(401) => AuthorizationError::SignInRequired.into(),
        Failure::Status(403) => WriteFileError::PermissionDenied,
        Failure::Status(404) => WriteFileError::NotFound,
        Failure::Unavailable | Failure::Status(429 | 500..=599) => {
            WriteFileError::Unavailable {
                message: error.to_string(),
            }
        }
        other => WriteFileError::Failed {
            message: other.to_string(),
        },
    }
}

fn closed() -> WriteFileError {
    WriteFileError::Failed {
        message: "write session is not open".into(),
    }
}

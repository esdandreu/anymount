use super::{OneDriveConnector, RequestCredential, one_drive_connector};
use crate::domain::{AuthorizationError, WriteFileError, WriteFileSession};
use futures::{future::LocalBoxFuture, io::AsyncWrite};
use std::{
    io, mem,
    pin::Pin,
    task::{Context, Poll},
};

// shortcut: buffer up to 1 MiB; use Graph upload sessions for larger files.
const MAX_WRITE_BYTES: usize = 1024 * 1024;

enum State<'a> {
    Staging {
        url: String,
        bytes: Vec<u8>,
        sealed: bool,
    },
    Failed(WriteFileError),
    Committing(LocalBoxFuture<'a, Result<(), WriteFileError>>),
    Completed(Result<(), WriteFileError>),
    Aborted,
}

pub struct OneDriveWriteSession<'a> {
    connector: &'a OneDriveConnector,
    state: State<'a>,
}

impl<'a> OneDriveWriteSession<'a> {
    pub fn new(connector: &'a OneDriveConnector, url: String) -> Self {
        Self {
            connector,
            state: State::Staging {
                url,
                bytes: Vec::new(),
                sealed: false,
            },
        }
    }
}

impl AsyncWrite for OneDriveWriteSession<'_> {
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
                message: "OneDrive writes are limited to 1 MiB".into(),
            };
            self.state = State::Failed(error.clone());
            return Poll::Ready(Err(error.into()));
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
impl WriteFileSession for OneDriveWriteSession<'_> {
    async fn finish(&mut self) -> Result<(), WriteFileError> {
        if let State::Staging { url, bytes, sealed } = &mut self.state {
            *sealed = true;
            let credential = self
                .connector
                .request_credentials(None)
                .await
                .map_err(auth_error)?;
            self.state = State::Committing(Box::pin(upload(
                self.connector,
                credential,
                mem::take(url),
                mem::take(bytes),
            )));
        }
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
    connector: &OneDriveConnector,
    credential: RequestCredential,
    url: String,
    bytes: Vec<u8>,
) -> Result<(), WriteFileError> {
    let request = oauth2::http::Request::builder()
        .method("PUT")
        .uri(url)
        .header("Authorization", format!("Bearer {}", credential.token))
        .header("Content-Type", "text/plain")
        .body(bytes)
        .map_err(|_| WriteFileError::Failed {
            message: "invalid OneDrive upload request".into(),
        })?;
    let response = one_drive_connector::runtime(connector)
        .request(request)
        .await
        .map_err(|_| WriteFileError::Unavailable {
            message: "OneDrive upload could not be confirmed".into(),
        })?;
    match response.status().as_u16() {
        200 | 201 => Ok(()),
        401 => {
            // Prepare the next explicit save; never send this replacement twice.
            connector
                .request_credentials(Some(credential.generation))
                .await
                .map_err(auth_error)?;
            Err(WriteFileError::Unavailable {
                message: "OneDrive rejected the upload; try saving again"
                    .into(),
            })
        }
        403 => Err(WriteFileError::PermissionDenied),
        404 => Err(WriteFileError::NotFound),
        status @ (429 | 500..=599) => Err(WriteFileError::Unavailable {
            message: format!(
                "OneDrive upload could not be confirmed (HTTP {status})"
            ),
        }),
        status => Err(WriteFileError::Failed {
            message: format!("OneDrive upload rejected (HTTP {status})"),
        }),
    }
}

fn auth_error(error: AuthorizationError) -> WriteFileError {
    match error {
        AuthorizationError::PermissionDenied => {
            WriteFileError::PermissionDenied
        }
        AuthorizationError::Temporary | AuthorizationError::SignInRequired => {
            WriteFileError::Unavailable {
                message: error.to_string(),
            }
        }
        _ => WriteFileError::Failed {
            message: error.to_string(),
        },
    }
}

fn closed() -> WriteFileError {
    WriteFileError::Failed {
        message: "write session is not open".into(),
    }
}

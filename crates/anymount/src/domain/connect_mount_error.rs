use std::path::PathBuf;
use thiserror::Error;

/// A mount could not be connected to its storage.
#[derive(Debug, Error)]
#[error("failed to connect mount at {path}: {message}")]
pub struct ConnectMountError {
    pub path: PathBuf,
    pub message: String,
}

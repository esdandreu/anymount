use std::path::PathBuf;
use thiserror::Error;

/// A mount could not be disconnected from its storage.
#[derive(Debug, Error)]
#[error("failed to disconnect mount at {path}: {message}")]
pub struct DisconnectMountError {
    pub path: PathBuf,
    pub message: String,
}

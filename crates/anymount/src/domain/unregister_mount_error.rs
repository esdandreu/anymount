use std::path::PathBuf;
use thiserror::Error;

/// A mount could not be unregistered.
#[derive(Debug, Error)]
#[error("failed to unregister mount at {path}: {message}")]
pub struct UnregisterMountError {
    pub path: PathBuf,
    pub message: String,
}

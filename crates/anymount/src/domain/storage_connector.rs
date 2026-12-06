use async_trait::async_trait;

use super::Storage;

/// Opens storage handles that share a record's live provider state.
#[async_trait(?Send)]
pub trait StorageConnector: Send + Sync {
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

    #[error("failed to connect {kind} storage: {message}")]
    Failed { kind: &'static str, message: String },
}

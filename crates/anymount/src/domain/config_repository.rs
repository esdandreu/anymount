use async_trait::async_trait;

use std::sync::Arc;

use super::{ConfigMetadata, CredentialUpdate};

/// Credentials captured from the session owning a record.
pub struct RecordCredentialUpdate<R> {
    pub record: Arc<R>,
    pub update: CredentialUpdate,
}

#[async_trait(?Send)]
pub trait ConfigRepository {
    type Record;
    type RecordId;

    fn list(&self) -> Box<dyn Iterator<Item = ConfigMetadata> + '_>;

    fn find(&self, name: &str) -> Result<Self::Record, ConfigLookupError>;

    /// Saves captured credentials if newer than the last durable save.
    ///
    /// Returns the saved generation, or `None` if there was no new update.
    /// The repository tracks that generation per record and advances it only
    /// after a durable write. Concurrent saves must be serialized, even if an
    /// awaiting caller is canceled.
    ///
    /// # Errors
    ///
    /// Returns an error if the record is unknown or the update fails to save.
    async fn save_credentials(
        &self,
        update: RecordCredentialUpdate<Self::RecordId>,
    ) -> Result<Option<u64>, SaveCredentialsError>;
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigLookupError {
    #[error("configuration '{name}' was not found or is ambiguous")]
    NotFound { name: String },
    #[error("configuration is invalid")]
    Invalid,
    #[error("configuration is already owned by another session")]
    Busy,
    #[error("configuration ownership could not be established")]
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("could not save the latest credential configuration")]
pub struct SaveCredentialsError;

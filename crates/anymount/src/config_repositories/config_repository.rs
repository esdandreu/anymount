use async_trait::async_trait;

use crate::config::{ConfigRecordId, LoadedConfig};
use crate::domain::ConfigMetadata;

#[async_trait(?Send)]
pub trait ConfigRepository {
    fn list(&self) -> Box<dyn Iterator<Item = ConfigMetadata> + '_>;

    fn find(&self, name: &str) -> Result<LoadedConfig, ConfigLookupError>;

    /// Saves the latest credentials if newer than the last durable save.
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
        record_id: &ConfigRecordId,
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

use async_trait::async_trait;

use super::{ConfigMetadata, ConfigRecordId, LoadedConfig};
use crate::drivers::oauth::RuntimeBounds;

#[async_trait(?Send)]
pub trait ConfigRepository: RuntimeBounds {
    fn list(&self) -> Box<dyn Iterator<Item = ConfigMetadata> + '_>;

    fn find(&self, name: &str) -> Result<LoadedConfig, ConfigLookupError>;

    /// Persists this record's latest credentials after the supplied generation.
    ///
    /// Concurrent saves for the same loaded record must be serialized, even
    /// if an awaiting caller is canceled. An already committed generation
    /// supersedes requests for the same or an older generation.
    ///
    /// # Errors
    ///
    /// Returns an error if the record is unknown or the update fails to save.
    async fn save_credentials(
        &self,
        record_id: &ConfigRecordId,
        after_generation: u64,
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

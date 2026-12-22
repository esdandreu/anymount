use async_trait::async_trait;

use super::{Config, CredentialUpdate};

#[async_trait(?Send)]
pub trait ConfigRepository {
    /// Lists saved settings, including credentials.
    fn list(&self) -> Box<dyn Iterator<Item = Config> + '_>;

    /// Reads the saved settings for a named configuration.
    ///
    /// # Errors
    ///
    /// Returns an error for missing, ambiguous, or invalid settings.
    fn find(&self, name: &str) -> Result<Config, ConfigLookupError>;

    /// Saves credential changes to the configuration currently named `name`.
    ///
    /// The caller must not assume that `name` still refers to a record it read
    /// earlier or that concurrent saves apply in order.
    ///
    /// # Errors
    ///
    /// Returns an error if the record cannot be identified or updated.
    async fn save_credentials(
        &self,
        name: &str,
        update: CredentialUpdate,
    ) -> Result<(), SaveCredentialsError>;
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigLookupError {
    #[error("configuration '{name}' was not found or is ambiguous")]
    NotFound { name: String },
    #[error("configuration is invalid")]
    Invalid,
}

/// The credential changes could not be saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("could not save configuration credentials")]
pub struct SaveCredentialsError;

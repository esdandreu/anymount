use std::path::PathBuf;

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

    /// Applies a partial update to the configuration currently named `name`.
    ///
    /// Omitted settings are unchanged. Changes in one update are applied
    /// together. The name is resolved at update time; concurrent updates
    /// need not apply in order.
    ///
    /// # Errors
    ///
    /// Returns an error for an empty update or if the record cannot be updated.
    async fn update(
        &self,
        name: &str,
        update: ConfigUpdate,
    ) -> Result<(), ConfigUpdateError>;
}

/// Changes to a saved configuration. Omitted fields keep their current values.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct ConfigUpdate {
    /// New mount path, without changing the saved configuration's name.
    pub path: Option<PathBuf>,
    /// Changes to the saved storage settings.
    pub storage: Option<StorageUpdate>,
}

/// An edit to the saved storage settings.
#[derive(Debug)]
#[non_exhaustive]
pub enum StorageUpdate {
    /// Changes credential fields without replacing the storage configuration.
    Credentials(CredentialUpdate),
}

impl From<CredentialUpdate> for ConfigUpdate {
    fn from(update: CredentialUpdate) -> Self {
        Self {
            storage: Some(StorageUpdate::Credentials(update)),
            ..Self::default()
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigLookupError {
    #[error("configuration '{name}' was not found or is ambiguous")]
    NotFound { name: String },
    #[error("configuration is invalid")]
    Invalid,
}

/// The configuration could not be updated.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("could not update configuration")]
pub struct ConfigUpdateError;

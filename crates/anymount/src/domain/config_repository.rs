use std::{fmt, path::PathBuf};

use async_trait::async_trait;

use super::{Config, CredentialUpdate, DriverConfig, StorageConfig};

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
    /// Changes to the saved mount settings.
    pub mount: MountConfigUpdate,
    /// Driver change, or `None` to keep the current driver settings.
    pub driver: Option<DriverUpdate>,
}

/// Changes to mount settings, excluding the name used to identify the record.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct MountConfigUpdate {
    /// New mount path, or `None` to keep the current path.
    pub path: Option<PathBuf>,
    /// Storage change, or `None` to keep the current storage settings.
    pub storage: Option<StorageUpdate>,
}

/// An edit to the saved driver settings.
#[non_exhaustive]
pub enum DriverUpdate {
    /// Replaces the entire driver configuration.
    Set(Box<dyn DriverConfig>),
    /// Removes the configured driver so the mount uses the default driver.
    Clear,
}

impl fmt::Debug for DriverUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Set(_) => "Set(..)",
            Self::Clear => "Clear",
        })
    }
}

/// An edit to the saved storage settings.
#[non_exhaustive]
pub enum StorageUpdate {
    /// Replaces the entire storage configuration, including credentials.
    Replace(Box<dyn StorageConfig>),
    /// Changes credential fields without replacing the storage configuration.
    Credentials(CredentialUpdate),
}

impl fmt::Debug for StorageUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Replace(_) => f.write_str("Replace(..)"),
            Self::Credentials(update) => {
                f.debug_tuple("Credentials").field(update).finish()
            }
        }
    }
}

impl From<CredentialUpdate> for ConfigUpdate {
    fn from(update: CredentialUpdate) -> Self {
        Self {
            mount: MountConfigUpdate {
                path: None,
                storage: Some(StorageUpdate::Credentials(update)),
            },
            driver: None,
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

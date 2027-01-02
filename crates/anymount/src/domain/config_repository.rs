use std::{fmt, path::PathBuf};

use async_trait::async_trait;

use super::{
    AccessMode, Config, CredentialUpdate, DriverConfig, StorageConfig,
};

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
    /// Dropping the future after polling it does not guarantee cancellation;
    /// the update may still be applied.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigUpdateError::Failed`] for an empty update or if the
    /// record cannot be updated. Returns
    /// [`ConfigUpdateError::DurabilityUnconfirmed`] if the update was applied
    /// but its durability could not be confirmed.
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
    /// New access mode, or `None` to keep the current mode.
    pub access_mode: Option<AccessMode>,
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

impl ConfigUpdate {
    /// Returns whether the update specifies no changes.
    pub fn is_empty(&self) -> bool {
        self.driver.is_none()
            && self.mount.path.is_none()
            && self.mount.access_mode.is_none()
            && match &self.mount.storage {
                None => true,
                Some(StorageUpdate::Replace(_)) => false,
                Some(StorageUpdate::Credentials(update)) => {
                    update.fields.is_empty()
                }
            }
    }
}

impl From<CredentialUpdate> for ConfigUpdate {
    fn from(update: CredentialUpdate) -> Self {
        Self {
            mount: MountConfigUpdate {
                storage: Some(StorageUpdate::Credentials(update)),
                ..MountConfigUpdate::default()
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

/// An error applying a configuration update.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ConfigUpdateError {
    /// The update was not applied.
    #[error("could not update configuration")]
    Failed,
    /// The replacement is visible, but its crash durability is unconfirmed.
    #[error(
        "configuration was updated, but crash durability could not be confirmed"
    )]
    DurabilityUnconfirmed,
}

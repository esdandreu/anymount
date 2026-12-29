use std::fmt;

use super::{CredentialUpdate, DriverConfig, MountConfigUpdate, StorageUpdate};

/// Changes to a saved configuration. Omitted fields keep their current values.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct ConfigUpdate {
    /// Changes to the saved mount settings.
    pub mount: MountConfigUpdate,
    /// Driver change, or `None` to keep the current driver settings.
    pub driver: Option<DriverUpdate>,
}

impl ConfigUpdate {
    /// Returns whether the update specifies no changes.
    pub fn is_empty(&self) -> bool {
        self.driver.is_none()
            && self.mount.path.is_none()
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
                path: None,
                storage: Some(StorageUpdate::Credentials(update)),
            },
            driver: None,
        }
    }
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

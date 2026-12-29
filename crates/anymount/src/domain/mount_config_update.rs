use std::{fmt, path::PathBuf};

use super::{CredentialUpdate, StorageConfig};

/// Changes to mount settings, excluding the name used to identify the record.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct MountConfigUpdate {
    /// New mount path, or `None` to keep the current path.
    pub path: Option<PathBuf>,
    /// Storage change, or `None` to keep the current storage settings.
    pub storage: Option<StorageUpdate>,
}

/// An edit to the saved storage settings.
#[non_exhaustive]
pub enum StorageUpdate {
    /// Replaces the entire storage configuration.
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

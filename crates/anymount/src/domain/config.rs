use serde::{Serialize, Serializer};
use std::path::PathBuf;

use super::{
    AuthorizationError, ConnectStorageError, DriverConfig, FolderPicker,
    StorageConnector,
};

pub struct Config {
    pub mount: MountConfig,
    pub driver: Option<Box<dyn DriverConfig>>,
}

pub struct MountConfig {
    pub name: String,
    pub path: PathBuf,
    pub storage: Box<dyn StorageConfig>,
}

/// Configures a storage provider.
///
/// Serialize settings as a map, or use a unit struct for providers with no
/// settings. The registry adds the reserved `type` field.
pub trait StorageConfig:
    erased_serde::Serialize + dyn_clone::DynClone + Send + Sync
{
    /// Returns the registration's kind, stored as `type`.
    fn kind(&self) -> &'static str;

    /// Creates a local connector for the host's stable record identity.
    ///
    /// Drivers may clone these settings first. Keep live state in the connector.
    ///
    /// # Errors
    ///
    /// Returns an error if storage settings and application defaults are invalid.
    fn create_connector(
        &self,
        identity: String,
    ) -> Result<Box<dyn StorageConnector>, ConnectStorageError>;

    /// Prepares folder selection for the host's stable record identity.
    ///
    /// Returns `None` when these settings do not support folder selection.
    ///
    /// # Errors
    ///
    /// Returns an error when the picker settings are invalid or setup fails.
    fn create_folder_picker(
        self: Box<Self>,
        _identity: String,
    ) -> Result<Option<Box<dyn FolderPicker>>, AuthorizationError> {
        Ok(None)
    }
}

#[derive(Serialize)]
struct TaggedStorageConfig<'a> {
    #[serde(rename = "type")]
    tag: &'static str,
    #[serde(flatten)]
    settings: &'a dyn erased_serde::Serialize,
}

impl Serialize for dyn StorageConfig {
    fn serialize<S: Serializer>(
        &self,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        TaggedStorageConfig {
            tag: self.kind(),
            settings: self,
        }
        .serialize(serializer)
    }
}

dyn_clone::clone_trait_object!(StorageConfig);

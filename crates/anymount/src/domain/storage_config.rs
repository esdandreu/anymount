mod folder_picker;

pub use folder_picker::{FolderPicker, FolderSelection, StorageFolder};

use super::{AuthorizationError, ConnectStorageError, StorageConnector};
use serde::{Serialize, Serializer};

/// Configures a storage provider.
///
/// Serialize settings as a map, or use a unit struct for providers with no
/// settings. Serializing a trait object adds the reserved `type` field.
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
    /// # Errors
    ///
    /// Returns [`CreateFolderPickerError::NotSupported`] if these settings do
    /// not support folder selection, or an authorization error if setup fails.
    fn create_folder_picker(
        self: Box<Self>,
        _identity: String,
    ) -> Result<Box<dyn FolderPicker>, CreateFolderPickerError> {
        Err(CreateFolderPickerError::NotSupported)
    }
}

dyn_clone::clone_trait_object!(StorageConfig);

impl Serialize for dyn StorageConfig {
    fn serialize<S: Serializer>(
        &self,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Tagged<'a> {
            r#type: &'static str,
            #[serde(flatten)]
            settings: &'a dyn erased_serde::Serialize,
        }

        Tagged {
            r#type: self.kind(),
            settings: self,
        }
        .serialize(serializer)
    }
}

/// Explains why a storage configuration cannot create a picker.
#[derive(Debug, thiserror::Error)]
pub enum CreateFolderPickerError {
    #[error("storage does not support folder picking")]
    NotSupported,
    #[error(transparent)]
    Authorization(#[from] AuthorizationError),
}

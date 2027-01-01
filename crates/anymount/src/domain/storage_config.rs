mod folder_picker;
mod storage_folder;
mod tagged_storage_config;

pub use folder_picker::{FolderPicker, FolderSelection};
pub use storage_folder::StorageFolder;

use super::{AuthorizationError, ConnectStorageError, StorageConnector};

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

/// Explains why a storage configuration cannot create a picker.
#[derive(Debug, thiserror::Error)]
pub enum CreateFolderPickerError {
    #[error("storage does not support folder picking")]
    NotSupported,
    #[error(transparent)]
    Authorization(#[from] AuthorizationError),
}

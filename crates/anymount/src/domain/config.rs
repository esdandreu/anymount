use super::{
    AccessMode, ConnectStorageError, CreateFolderPickerError, DriverConfig,
    FolderPicker, Storage, StorageConfig,
};
use std::path::PathBuf;

pub struct Config {
    pub mount: MountConfig,
    pub driver: Option<Box<dyn DriverConfig>>,
}

pub struct MountConfig {
    pub name: String,
    pub path: PathBuf,
    /// Restricts the mount to read access.
    pub read_only: bool,
    pub storage: Box<dyn StorageConfig>,
}

impl MountConfig {
    /// Opens storage and applies this mount's access policy.
    ///
    /// # Errors
    ///
    /// Returns an error if the provider cannot create a connector or open storage.
    pub async fn connect_storage(
        &self,
    ) -> Result<Box<dyn Storage>, ConnectStorageError> {
        let connector = self.storage.create_connector(self.name.clone())?;
        let storage = connector.connect().await?;
        Ok(storage.restrict_access(AccessMode::new(self.read_only)))
    }

    /// Prepares a folder picker restricted by this mount's policy.
    ///
    /// # Errors
    ///
    /// Returns an error if picking is unsupported or setup fails.
    pub fn folder_picker(
        &self,
    ) -> Result<Box<dyn FolderPicker>, CreateFolderPickerError> {
        let picker = self
            .storage
            .clone()
            .create_folder_picker(self.name.clone())?;
        Ok(picker.restrict_access(AccessMode::new(self.read_only)))
    }
}

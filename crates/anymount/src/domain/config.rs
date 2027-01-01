use super::{
    AccessMode, ConnectStorageError, CreateFolderPickerError, DriverConfig,
    MountFolderPicker, MountRuntime, StorageConfig,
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
    /// Prepares a provider connection and applies this mount's policy.
    ///
    /// # Errors
    ///
    /// Returns an error if the provider settings cannot create a connector.
    pub fn runtime(&self) -> Result<MountRuntime, ConnectStorageError> {
        let connector = self.storage.create_connector(self.name.clone())?;
        Ok(MountRuntime::new(
            connector,
            AccessMode::for_mount(self.read_only),
        ))
    }

    /// Prepares a folder picker restricted by this mount's policy.
    ///
    /// # Errors
    ///
    /// Returns an error if picking is unsupported or setup fails.
    pub fn folder_picker(
        &self,
    ) -> Result<MountFolderPicker, CreateFolderPickerError> {
        let picker = self
            .storage
            .clone()
            .create_folder_picker(self.name.clone())?;
        Ok(MountFolderPicker::new(
            picker,
            AccessMode::for_mount(self.read_only),
        ))
    }
}

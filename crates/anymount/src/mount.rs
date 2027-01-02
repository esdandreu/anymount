use crate::domain::{
    AccessMode, Config, CreateFolderPickerError, FolderPicker, Mount,
    MountConfig, MountError as DomainMountError, Storage,
};
use crate::drivers::{NoDefaultDriver, adapters::ReadOnlyPicker, init_driver};
use crate::storages::WriteProtectedStorage;

/// Applies the requested access restriction to mounted storage.
pub fn restrict_storage(
    storage: Box<dyn Storage>,
    mode: AccessMode,
) -> Box<dyn Storage> {
    match mode {
        AccessMode::Read => Box::new(WriteProtectedStorage::new(storage)),
        AccessMode::ReadWrite => storage,
    }
}

impl MountConfig {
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
        Ok(ReadOnlyPicker::restrict(
            picker,
            AccessMode::new(self.read_only),
        ))
    }
}

/// Creates a connector and mounts the selected configuration.
///
/// # Errors
///
/// Propagates driver selection and mount errors.
pub async fn mount(config: &Config) -> Result<Box<dyn Mount>, MountError> {
    init_driver(config.driver.as_deref())?
        .mount(&config.mount)
        .await
        .map_err(MountError::from)
}

#[derive(Debug, thiserror::Error)]
pub enum MountError {
    #[error(transparent)]
    DriverSelection(#[from] NoDefaultDriver),

    #[error("failed to mount: {0}")]
    CannotMount(#[from] DomainMountError),
}

#[cfg(test)]
mod tests {
    use super::mount;
    use std::path::PathBuf;

    use crate::domain::{AuthorizationError, Config, MountConfig};
    use crate::test_utils::mocks::{EmptyStorageConfig, NoOpDriverConfig};

    #[tokio::test]
    async fn folder_picker_cannot_widen_read_only_mount_access() {
        let root = tempfile::tempdir().expect("temporary directory");
        std::fs::create_dir(root.path().join("child")).expect("create child");
        let mount = MountConfig {
            name: "workspace".into(),
            path: "workspace".into(),
            read_only: true,
            storage: serde_json::from_value(serde_json::json!({
                "type": "local",
                "path": root.path(),
            }))
            .expect("local config"),
        };
        let picker = mount.folder_picker().expect("read-only picker");

        assert_eq!(
            picker.list(None).await.expect("list folders")[0].id,
            "child"
        );
        picker
            .select("child", false)
            .await
            .expect("select read-only child");
        assert!(matches!(
            picker.select("child", true).await,
            Err(AuthorizationError::PermissionDenied)
        ));
        assert!(matches!(
            picker.create(None, "new").await,
            Err(AuthorizationError::PermissionDenied)
        ));
    }

    #[tokio::test]
    async fn mounts_with_an_explicit_driver() {
        let config = Config {
            driver: Some(Box::new(NoOpDriverConfig)),
            mount: MountConfig {
                name: "workspace".to_owned(),
                path: PathBuf::from("workspace"),
                read_only: false,
                storage: Box::new(EmptyStorageConfig),
            },
        };

        let mount = mount(&config).await.expect("mount should succeed");

        assert_eq!(mount.name(), "no-op");
    }
}

use crate::domain::{LoadedConfig, Mount};
use crate::drivers::NoDefaultDriver;

/// Mounts using the record's existing connector.
///
/// # Errors
///
/// Propagates driver selection and mount errors.
pub async fn mount(
    record: &LoadedConfig,
) -> Result<Box<dyn Mount>, MountError> {
    record.mount().await
}

#[derive(Debug, thiserror::Error)]
pub enum MountError {
    #[error("saved authorization requires an owned configuration")]
    Unowned,

    #[error(transparent)]
    DriverSelection(#[from] NoDefaultDriver),

    #[error("failed to mount: {0}")]
    CannotMount(#[from] crate::domain::MountError),
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::LoadedConfig;
    use crate::domain::{Config, MountConfig};
    use crate::test_utils::mocks::{EmptyStorageConfig, NoOpDriverConfig};

    #[tokio::test]
    async fn mounts_with_an_explicit_driver() {
        let config = Config {
            driver: Some(Box::new(NoOpDriverConfig)),
            mount: MountConfig {
                name: "workspace".to_owned(),
                path: PathBuf::from("workspace"),
                storage: Box::new(EmptyStorageConfig),
            },
        };

        let record = LoadedConfig::new(config, "workspace".to_owned())
            .expect("open storage session");
        let mount = super::mount(&record).await.expect("mount should succeed");

        assert_eq!(mount.name(), "no-op");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn oauth_mount_requires_repository_ownership() {
        use crate::ConfigDir;
        use crate::connected_mount::{ConnectError, ConnectedMount};
        use crate::domain::{ConfigRepository, StorageConfig};
        use std::sync::Arc;

        let directory = tempfile::tempdir().expect("directory");
        std::fs::write(
            directory.path().join("workspace.json"),
            r#"{"path":"workspace","storage":{"type":"test","bucket":"bucket","username":"user","password":"secret"}}"#,
        )
        .expect("write config");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        let metadata = repository.list().next().expect("metadata");
        assert_eq!(metadata.name, "workspace");
        let storage: Box<dyn StorageConfig> = serde_json::from_str(
            r#"{"type":"test","bucket":"bucket","username":"user","password":"secret"}"#,
        )
        .expect("storage config");
        let record = LoadedConfig::new(
            Config {
                driver: Some(Box::new(NoOpDriverConfig)),
                mount: MountConfig {
                    name: metadata.name,
                    path: metadata.path,
                    storage,
                },
            },
            "workspace".to_owned(),
        )
        .expect("connector");
        assert!(record.connector().connect().await.is_ok());
        assert!(matches!(
            record.mount().await,
            Err(super::MountError::Unowned)
        ));
        assert!(matches!(
            ConnectedMount::connect(&record, Arc::new(repository.clone()))
                .await,
            Err(ConnectError::Mount(super::MountError::Unowned))
        ));
        let owned = repository
            .find("workspace")
            .expect("unowned attempt did not acquire the record")
            .with_test_connector(
                Box::new(NoOpDriverConfig),
                Arc::clone(record.connector()),
            );
        assert!(owned.mount().await.is_ok());
    }
}

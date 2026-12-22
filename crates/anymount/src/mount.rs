use crate::domain::{ConnectStorageError, Mount};
use crate::drivers::NoDefaultDriver;
use crate::loaded_config::LoadedConfig;

/// Creates a connector and mounts the selected configuration.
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
    CannotMount(crate::domain::MountError),
}

impl From<crate::domain::MountError> for MountError {
    fn from(error: crate::domain::MountError) -> Self {
        match error {
            crate::domain::MountError::CannotConnectStorage(
                ConnectStorageError::CredentialPersistenceRequired,
            ) => Self::Unowned,
            error => Self::CannotMount(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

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

        let record = super::LoadedConfig::new(config, "workspace".to_owned())
            .expect("load config");
        let mount = super::mount(&record).await.expect("mount should succeed");

        assert_eq!(mount.name(), "no-op");
    }
}

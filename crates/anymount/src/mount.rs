use crate::drivers::DriverInitError;
use crate::{domain::Mount, loaded_config::LoadedConfig};

/// Mounts a configuration without a native credential watcher.
///
/// # Errors
///
/// Native saved OAuth mounts require `ConnectedMount::connect` to save renewals.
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

    #[error("use ConnectedMount::connect for native OAuth mounts")]
    RequiresCredentialWatch,

    #[error(transparent)]
    DriverSelection(#[from] DriverInitError),

    #[error("failed to mount: {0}")]
    CannotMount(crate::domain::MountError),
}

impl From<crate::domain::MountError> for MountError {
    fn from(error: crate::domain::MountError) -> Self {
        match error {
            crate::domain::MountError::CannotConnectStorage(
                crate::domain::ConnectStorageError::CredentialPersistenceRequired,
            ) => Self::Unowned,
            error => Self::CannotMount(error),
        }
    }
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
}

use crate::drivers::NoDefaultDriver;
use crate::{config::LoadedConfig, domain::Mount};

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
    CannotMount(#[from] crate::domain::MountError),
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::LoadedConfig;
    use crate::config::{Config, MountConfig};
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

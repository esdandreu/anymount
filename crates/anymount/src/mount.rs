use crate::domain::{
    Config, ConnectorContext, Mount, MountError as DomainMountError,
};
use crate::drivers::{NoDefaultDriver, init_driver};

/// Creates a connector and mounts the selected configuration.
///
/// # Errors
///
/// Propagates driver selection and mount errors.
pub async fn mount(
    config: &Config,
    context: &ConnectorContext,
) -> Result<Box<dyn Mount>, MountError> {
    init_driver(config.driver.as_deref())?
        .mount(&config.mount, context)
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

    use crate::domain::{Config, ConnectorContext, MountConfig};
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

        let mount = mount(&config, &ConnectorContext::default())
            .await
            .expect("mount should succeed");

        assert_eq!(mount.name(), "no-op");
    }
}

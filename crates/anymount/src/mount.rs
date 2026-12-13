use crate::domain::{Config, Mount};
use crate::drivers::{DriverInitError, init_driver};

/// Creates a connector and mounts the selected configuration.
///
/// # Errors
///
/// Propagates driver selection and mount errors.
pub async fn mount(config: &Config) -> Result<Box<dyn Mount>, MountError> {
    let mount = &config.mount;
    let storage = mount.storage.clone();
    let identity = mount.name.clone();
    let open = Box::new(move || {
        crate::storages::create_connector(storage.as_ref(), identity)
    });
    init_driver(config.driver.as_deref())?
        .mount(&mount.name, &mount.path, open)
        .await
        .map_err(MountError::from)
}

#[derive(Debug, thiserror::Error)]
pub enum MountError {
    #[error(transparent)]
    DriverSelection(#[from] DriverInitError),

    #[error("failed to mount: {0}")]
    CannotMount(#[from] crate::domain::MountError),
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

        let mount = super::mount(&config).await.expect("mount should succeed");

        assert_eq!(mount.name(), "no-op");
    }
}

use crate::connector::ConfiguredConnector;
use std::path::PathBuf;

use async_trait::async_trait;

use super::{ConfigMetadata, ConnectStorageError, Mount};

#[cfg_attr(test, mockall::automock)]
#[async_trait(?Send)]
pub trait Driver {
    /// Registers a mount. No-op if a mount was already registered with the same
    /// configuration.
    ///
    /// Native drivers must keep the connector until callbacks and background
    /// work have drained, and release it before reporting disconnect complete.
    async fn mount(
        &self,
        config: &ConfigMetadata,
        connector: ConfiguredConnector,
    ) -> Result<Box<dyn Mount>, MountError>;
    /// Unregisters a mount. No-op if the mount is not registered.
    async fn unmount(&self, name: &str) -> Result<(), MountError>;

    fn kind(&self) -> &'static str {
        std::any::type_name::<Self>()
    }
}

#[typetag::serde(tag = "type")]
pub trait DriverConfig: Send + Sync {
    fn init(&self) -> Box<dyn Driver>;

    fn kind(&self) -> &'static str {
        std::any::type_name::<Self>()
    }
}

/// Driver config with a priority value to determine which is the default driver
/// configuration. The driver configuration with the highest priority will be
/// used by default when the mount does not specify any driver. Users of this
/// library can override the default driver by submitting a their own drivers
/// with a higher priority.
pub struct DefaultDriverConfig {
    pub priority: i32,
    pub config: &'static dyn DriverConfig,
}

inventory::collect!(DefaultDriverConfig);

#[derive(Debug, thiserror::Error)]
pub enum MountError {
    /// The storage configuration could not be connected.
    #[error(transparent)]
    CannotConnectStorage(#[from] ConnectStorageError),

    /// A path conflict. Typically the path is already mounted or not accessible
    /// in some way.
    #[error("failed to mount at {path}: {message}")]
    CannotMountAtPath { path: PathBuf, message: String },
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::domain::{Config, LoadedConfig, MountConfig};
    use crate::test_utils::mocks::{EmptyStorageConfig, NoOpDriver, NoOpMount};

    #[tokio::test]
    async fn driver_and_mount_work_through_trait_objects() {
        let driver: Box<dyn Driver> = Box::new(NoOpDriver::default());
        let config = record("local");
        let mount = driver
            .mount(&config.metadata(), Arc::clone(config.connector()))
            .await
            .expect("mount should succeed");
        mount.connect().await.expect("connect should succeed");
        driver
            .unmount(mount.name())
            .await
            .expect("unmount should succeed");
    }

    #[tokio::test]
    async fn driver_lifecycle_is_callable_through_trait_object() {
        let mut mock_driver = MockDriver::new();
        mock_driver
            .expect_mount()
            .withf(|config, _| config.name == "test")
            .times(1)
            .returning(|_, _| {
                let mount: Box<dyn Mount> = Box::new(NoOpMount::default());
                Ok(mount)
            });
        mock_driver
            .expect_unmount()
            .withf(|name| name == "no-op")
            .times(1)
            .returning(|_| Ok(()));
        let driver: Box<dyn Driver> = Box::new(mock_driver);
        let config = record("test");
        let mount = driver
            .mount(&config.metadata(), Arc::clone(config.connector()))
            .await
            .expect("mount should succeed");
        mount.connect().await.expect("mount should connect");
        mount.disconnect().await.expect("mount should disconnect");
        mount.unregister().await.expect("mount should unregister");
        driver
            .unmount(mount.name())
            .await
            .expect("unmount should succeed");
    }

    fn record(name: &str) -> LoadedConfig {
        LoadedConfig::new(
            Config {
                mount: MountConfig {
                    name: name.to_owned(),
                    path: PathBuf::from("/"),
                    storage: Box::new(EmptyStorageConfig),
                },
                driver: None,
            },
            name.to_owned(),
        )
        .expect("open storage session")
    }
}

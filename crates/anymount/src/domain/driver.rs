use async_trait::async_trait;
use std::path::PathBuf;

use super::{ConnectStorageError, ConnectorContext, Mount, MountConfig};

#[cfg_attr(test, mockall::automock)]
#[async_trait(?Send)]
pub trait Driver {
    /// Registers a mount using the configured storage.
    async fn mount(
        &self,
        config: &MountConfig,
        context: &ConnectorContext,
    ) -> Result<Box<dyn Mount>, MountError>;
    /// Unregisters a mount. No-op if the mount is not registered.
    async fn unmount(&self, name: &str) -> Result<(), MountError>;

    fn kind(&self) -> &'static str {
        std::any::type_name::<Self>()
    }
}

#[typetag::serde(tag = "type")]
pub trait DriverConfig: Send + Sync {
    /// Constructs the driver without opening mounted storage.
    fn init(&self) -> Box<dyn Driver>;

    fn kind(&self) -> &'static str {
        std::any::type_name::<Self>()
    }
}

/// Registers a default driver candidate; the highest priority wins.
///
/// Extension crates can submit a higher-priority candidate via `inventory`.
pub struct DefaultDriverConfig {
    pub priority: i32,
    pub config: &'static dyn DriverConfig,
}

inventory::collect!(DefaultDriverConfig);

impl DefaultDriverConfig {
    /// Lists registered default driver candidates in unspecified order.
    pub fn list() -> impl Iterator<Item = &'static Self> {
        inventory::iter::<Self>.into_iter()
    }
}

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
    use super::*;
    use crate::test_utils::mocks::{EmptyStorageConfig, NoOpMount};

    #[tokio::test]
    async fn driver_lifecycle_is_callable_through_trait_object() {
        let mut mock_driver = MockDriver::new();
        mock_driver
            .expect_mount()
            .withf(|config, _| {
                config.name == "test"
                    && config.path == std::path::Path::new("/tmp/test")
            })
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
        let mount = driver
            .mount(
                &MountConfig {
                    name: "test".into(),
                    path: "/tmp/test".into(),
                    storage: Box::new(EmptyStorageConfig),
                },
                &ConnectorContext::default(),
            )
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
}

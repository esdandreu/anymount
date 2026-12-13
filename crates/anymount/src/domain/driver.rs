use async_trait::async_trait;
use std::{any::Any, path::PathBuf, rc::Rc};

use super::{ConfigMetadata, ConnectStorageError, Mount, StorageConnector};

#[cfg_attr(test, mockall::automock)]
#[async_trait(?Send)]
pub trait Driver {
    /// Registers a mount using the configured storage.
    ///
    /// Drivers must keep the connector until callbacks and background
    /// work have drained, and release it before reporting disconnect complete.
    async fn mount(
        &self,
        config: &ConfigMetadata,
        open: OpenConnector,
    ) -> Result<Box<dyn Mount>, MountError>;
    /// Unregisters a mount. No-op if the mount is not registered.
    async fn unmount(&self, name: &str) -> Result<(), MountError>;

    fn kind(&self) -> &'static str {
        std::any::type_name::<Self>()
    }
}

/// Opens storage on the executor chosen by the driver.
///
/// Only this constructor crosses threads; the connector remains local.
pub type OpenConnector =
    Box<dyn FnOnce() -> Result<OpenedConnector, ConnectStorageError> + Send>;

pub struct OpenedConnector {
    pub connector: Rc<dyn StorageConnector>,
    pub observe: Option<
        Box<
            dyn FnOnce(
                Rc<dyn StorageConnector>,
                futures::channel::oneshot::Receiver<()>,
            )
                -> futures::future::LocalBoxFuture<'static, ()>,
        >,
    >,
}

#[typetag::serde(tag = "type")]
pub trait DriverConfig: Send + Sync + Any {
    fn kind(&self) -> &'static str {
        std::any::type_name::<Self>()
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
        let config = metadata("test");
        let mount = driver
            .mount(
                &config,
                Box::new(|| {
                    Ok(OpenedConnector {
                        connector: Rc::new(EmptyStorageConfig),
                        observe: None,
                    })
                }),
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

    fn metadata(name: &str) -> ConfigMetadata {
        ConfigMetadata {
            name: name.to_owned(),
            path: PathBuf::from("/"),
            storage_type: "empty".to_owned(),
        }
    }
}

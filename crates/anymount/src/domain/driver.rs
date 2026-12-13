use async_trait::async_trait;
use std::{
    any::Any,
    path::{Path, PathBuf},
    rc::Rc,
};

use super::{ConnectStorageError, Mount, StorageConnector};

#[cfg_attr(test, mockall::automock)]
#[async_trait(?Send)]
pub trait Driver {
    /// Registers a mount using the configured storage.
    async fn mount(
        &self,
        name: &str,
        path: &Path,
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
pub type OpenConnector = Box<
    dyn FnOnce() -> Result<Rc<dyn StorageConnector>, ConnectStorageError>
        + Send,
>;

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
            .withf(|name, path, _| {
                name == "test" && path == Path::new("/tmp/test")
            })
            .times(1)
            .returning(|_, _, _| {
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
                "test",
                Path::new("/tmp/test"),
                Box::new(|| Ok(Rc::new(EmptyStorageConfig))),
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

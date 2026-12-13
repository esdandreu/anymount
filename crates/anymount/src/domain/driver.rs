use async_trait::async_trait;
use std::path::PathBuf;

use super::{ConfigMetadata, ConnectStorageError, Mount};

#[cfg_attr(test, mockall::automock)]
#[async_trait(?Send)]
pub trait Driver<C> {
    /// Registers a mount. No-op if a mount was already registered with the same
    /// configuration.
    ///
    /// Native drivers must keep the connector until callbacks and background
    /// work have drained, and release it before reporting disconnect complete.
    async fn mount(
        &self,
        config: &ConfigMetadata,
        connector: C,
    ) -> Result<Box<dyn Mount>, MountError>;
    /// Unregisters a mount. No-op if the mount is not registered.
    async fn unmount(&self, name: &str) -> Result<(), MountError>;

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
    use std::rc::Rc;

    use super::*;
    use crate::test_utils::mocks::{NoOpDriver, NoOpMount};

    #[tokio::test]
    async fn driver_accepts_local_handles_through_trait_objects() {
        let driver: Box<dyn Driver<Rc<str>>> = Box::new(NoOpDriver::default());
        let config = metadata("local");
        let mount = driver
            .mount(&config, Rc::from(config.name.as_str()))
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
            .withf(|config, connector: &Rc<str>| {
                config.name == "test" && connector.as_ref() == "test"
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
        let driver: Box<dyn Driver<Rc<str>>> = Box::new(mock_driver);
        let config = metadata("test");
        let mount = driver
            .mount(&config, Rc::from(config.name.as_str()))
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

use async_trait::async_trait;
use futures::channel::oneshot;
use std::path::PathBuf;

use super::{ConnectStorageError, Mount, MountConfig, StorageConnector};

#[cfg_attr(test, mockall::automock)]
#[async_trait(?Send)]
pub trait Driver {
    /// Registers a mount using the configured storage.
    async fn mount(
        &self,
        config: &MountConfig,
    ) -> Result<Box<dyn Mount>, MountError>;

    /// Registers a mount with an optional observer on the connector's executor.
    ///
    /// Drivers without observation support drop the observer and mount normally.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Driver::mount`].
    async fn mount_with_observer(
        &self,
        config: &MountConfig,
        observer: ConnectorObservation,
    ) -> Result<Box<dyn Mount>, MountError> {
        drop(observer);
        self.mount(config).await
    }

    /// Unregisters a mount. No-op if the mount is not registered.
    async fn unmount(&self, name: &str) -> Result<(), MountError>;

    fn kind(&self) -> &'static str {
        std::any::type_name::<Self>()
    }
}

/// Carries an observer to the executor that opens the connector.
pub struct ConnectorObservation(Box<dyn ConnectorObserver + Send>);

impl ConnectorObservation {
    /// Prepares an observer to move to the connector's executor.
    pub fn new(observer: impl ConnectorObserver + Send + 'static) -> Self {
        Self(Box::new(observer))
    }

    /// Observes the connector until its storage has drained.
    pub async fn observe(
        self,
        connector: &dyn StorageConnector,
        stopped: oneshot::Receiver<()>,
    ) {
        self.0.observe(connector, stopped).await;
    }
}

impl std::fmt::Debug for ConnectorObservation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectorObservation")
            .finish_non_exhaustive()
    }
}

/// Observes the live connector on its owning executor.
#[async_trait(?Send)]
pub trait ConnectorObserver {
    /// Runs alongside connection and requests, then finishes after storage drains.
    ///
    /// The stop signal is sent once the driver has dropped the live storage.
    /// The observer can finish asynchronously after that signal.
    async fn observe(
        self: Box<Self>,
        connector: &dyn StorageConnector,
        stopped: oneshot::Receiver<()>,
    );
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
            .withf(|config| {
                config.name == "test"
                    && config.path == std::path::Path::new("/tmp/test")
            })
            .times(1)
            .returning(|_| {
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
            .mount(&MountConfig {
                name: "test".into(),
                path: "/tmp/test".into(),
                storage: Box::new(EmptyStorageConfig),
            })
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

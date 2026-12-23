use super::windows_mount::WindowsMount;
use crate::domain::{
    ConnectorObservation, Driver, DriverConfig, Mount, MountConfig, MountError,
};
use crate::drivers::adapters::blocking_storage::BlockingStorage;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// Configuration for the Windows CloudFilter driver.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize)]
pub struct WindowsDriverConfig;

#[typetag::serde(name = "windows")]
impl DriverConfig for WindowsDriverConfig {
    fn init(&self) -> Box<dyn Driver> {
        Box::new(WindowsDriver)
    }
}

inventory::submit! {
    crate::domain::DefaultDriverConfig {
        priority: 0,
        config: &WindowsDriverConfig,
    }
}

/// Creates Windows CloudFilter mounts.
pub struct WindowsDriver;

#[async_trait(?Send)]
impl Driver for WindowsDriver {
    async fn mount(
        &self,
        mount: &MountConfig,
    ) -> Result<Box<dyn Mount>, MountError> {
        mount_storage(mount, None).await
    }

    async fn mount_with_observer(
        &self,
        mount: &MountConfig,
        observer: ConnectorObservation,
    ) -> Result<Box<dyn Mount>, MountError> {
        mount_storage(mount, Some(observer)).await
    }

    async fn unmount(&self, _name: &str) -> Result<(), MountError> {
        Ok(())
    }
}

async fn mount_storage(
    mount: &MountConfig,
    observer: Option<ConnectorObservation>,
) -> Result<Box<dyn Mount>, MountError> {
    let name = &mount.name;
    let path = &mount.path;
    let managed = observer.is_some();
    let storage = BlockingStorage::open_mount(mount, observer).await?;
    let mounted =
        WindowsMount::new(name.to_owned(), path.to_path_buf(), storage)
            .map_err(|source| MountError::CannotMountAtPath {
                path: path.to_path_buf(),
                message: source.to_string(),
            })?;
    if !managed && !mounted.is_connected() {
        mounted.connect().await.map_err(|source| {
            MountError::CannotMountAtPath {
                path: path.to_path_buf(),
                message: source.message,
            }
        })?;
    }
    Ok(Box::new(mounted))
}

#[cfg(test)]
mod tests {
    use super::{WindowsDriver, WindowsDriverConfig};
    use crate::drivers::init_driver;

    #[test]
    fn config_initializes_the_windows_driver() {
        let driver = init_driver(Some(&WindowsDriverConfig))
            .expect("Windows driver should be registered");
        assert_eq!(driver.kind(), std::any::type_name::<WindowsDriver>());
    }
}

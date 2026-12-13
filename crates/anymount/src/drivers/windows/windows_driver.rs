use super::native_storage::NativeStorage;
use super::windows_mount::WindowsMount;
use crate::drivers::ConfiguredConnector;
use crate::{
    domain::{Driver, Mount, MountError},
    drivers::DriverConfig,
};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Configuration for the Windows CloudFilter driver.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize)]
pub struct WindowsDriverConfig;

#[typetag::serde(name = "windows")]
impl DriverConfig for WindowsDriverConfig {
    fn init(&self) -> Box<dyn Driver<ConfiguredConnector>> {
        Box::new(WindowsDriver)
    }
}

inventory::submit! {
    crate::drivers::DefaultDriverConfig {
        priority: 0,
        config: &WindowsDriverConfig,
    }
}

/// Creates Windows CloudFilter mounts.
pub struct WindowsDriver;

#[async_trait(?Send)]
impl Driver<ConfiguredConnector> for WindowsDriver {
    async fn mount(
        &self,
        name: &str,
        path: &Path,
        connector: ConfiguredConnector,
    ) -> std::result::Result<Box<dyn Mount>, MountError> {
        let storage =
            tokio::task::spawn_blocking(move || NativeStorage::open(connector))
                .await
                .map_err(|source| MountError::CannotMountAtPath {
                    path: path.to_path_buf(),
                    message: source.to_string(),
                })??;
        WindowsMount::new(name.to_owned(), path.to_path_buf(), storage)
            .map(|mount| Box::new(mount) as Box<dyn Mount>)
            .map_err(|source| MountError::CannotMountAtPath {
                path: path.to_path_buf(),
                message: source.to_string(),
            })
    }

    async fn unmount(&self, _name: &str) -> Result<(), MountError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{WindowsDriver, WindowsDriverConfig};
    use crate::drivers::DriverConfig;

    #[test]
    fn config_initializes_empty_driver() {
        let driver = WindowsDriverConfig.init();

        assert_eq!(driver.kind(), std::any::type_name::<WindowsDriver>());
    }
}

use super::native_storage::NativeStorage;
use super::windows_mount::WindowsMount;
use crate::domain::OpenConnector;
use crate::{
    domain::{ConfigMetadata, Driver, DriverConfig, Mount, MountError},
    drivers::DriverAdapter,
};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// Configuration for the Windows CloudFilter driver.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize)]
pub struct WindowsDriverConfig;

#[typetag::serde(name = "windows")]
impl DriverConfig for WindowsDriverConfig {}

impl From<&WindowsDriverConfig> for WindowsDriver {
    fn from(_: &WindowsDriverConfig) -> Self {
        Self
    }
}

inventory::submit! { DriverAdapter::new::<WindowsDriverConfig, WindowsDriver>() }

inventory::submit! {
    crate::drivers::DefaultDriverConfig {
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
        config: &ConfigMetadata,
        open: OpenConnector,
    ) -> Result<Box<dyn Mount>, MountError> {
        let storage =
            tokio::task::spawn_blocking(move || NativeStorage::open(open))
                .await
                .map_err(|source| MountError::CannotMountAtPath {
                    path: config.path.clone(),
                    message: source.to_string(),
                })??;
        WindowsMount::new(config.name.clone(), config.path.clone(), storage)
            .map(|mount| Box::new(mount) as Box<dyn Mount>)
            .map_err(|source| MountError::CannotMountAtPath {
                path: config.path.clone(),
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
    use crate::drivers::init_driver;

    #[test]
    fn config_initializes_the_windows_driver() {
        let driver = init_driver(Some(&WindowsDriverConfig))
            .expect("Windows driver should be registered");
        assert_eq!(driver.kind(), std::any::type_name::<WindowsDriver>());
    }
}

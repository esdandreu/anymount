use super::native_storage::NativeStorage;
use super::windows_mount::WindowsMount;
use crate::{
    domain::{Driver, DriverConfig, Mount, MountConfig, MountError},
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
        mount: &MountConfig,
    ) -> std::result::Result<Box<dyn Mount>, MountError> {
        let name = &mount.name;
        let path = &mount.path;
        let storage = NativeStorage::open_mount(mount).await?;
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
    use crate::drivers::init_driver;

    #[test]
    fn config_initializes_the_windows_driver() {
        let driver = init_driver(Some(&WindowsDriverConfig))
            .expect("Windows driver should be registered");
        assert_eq!(driver.kind(), std::any::type_name::<WindowsDriver>());
    }
}

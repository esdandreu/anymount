use super::native_storage::NativeStorage;
use super::windows_mount::WindowsMount;
use crate::{
    domain::{Driver, DriverConfig, Mount, MountError},
    drivers::{DriverAdapter, DriverProvider, OpenConnector},
};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::{cell::Cell, path::Path};

/// Configuration for the Windows CloudFilter driver.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize)]
pub struct WindowsDriverConfig;

#[typetag::serde(name = "windows")]
impl DriverConfig for WindowsDriverConfig {}

impl DriverProvider for WindowsDriverConfig {
    fn init(&self, open: OpenConnector) -> Box<dyn Driver> {
        Box::new(WindowsDriver {
            open: Cell::new(Some(open)),
        })
    }
}

inventory::submit! { DriverAdapter::new::<WindowsDriverConfig>() }

inventory::submit! {
    crate::drivers::DefaultDriverConfig {
        priority: 0,
        config: &WindowsDriverConfig,
    }
}

/// Creates Windows CloudFilter mounts.
pub struct WindowsDriver {
    open: Cell<Option<OpenConnector>>,
}

#[async_trait(?Send)]
impl Driver for WindowsDriver {
    async fn mount(
        &self,
        name: &str,
        path: &Path,
    ) -> std::result::Result<Box<dyn Mount>, MountError> {
        let open =
            self.open
                .take()
                .ok_or_else(|| MountError::CannotMountAtPath {
                    path: path.to_path_buf(),
                    message: "driver has already been used to mount".into(),
                })?;
        let storage =
            tokio::task::spawn_blocking(move || NativeStorage::open(open))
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
    use crate::drivers::init_driver;

    #[test]
    fn config_initializes_driver_without_opening_storage() {
        let driver = init_driver(
            Some(&WindowsDriverConfig),
            Box::new(|| panic!("initialization should not open storage")),
        )
        .expect("Windows driver should be registered");

        assert_eq!(driver.kind(), std::any::type_name::<WindowsDriver>());
    }
}

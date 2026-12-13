use std::sync::Arc;

use super::get_default_driver_config::{
    NoDefaultDriver, get_default_driver_config,
};
use crate::domain::{Driver, DriverConfig, StorageConnector};

/// Initializes the configured driver or the default driver.
pub fn init_driver(
    config: Option<&dyn DriverConfig>,
) -> Result<Box<dyn Driver>, NoDefaultDriver> {
    let config = match config {
        Some(config) => config,
        None => get_default_driver_config()?,
    };
    Ok(config.init())
}

/// The connector handle passed to the selected host's mount driver.
#[cfg(not(target_arch = "wasm32"))]
pub type ConfiguredConnector = Arc<dyn StorageConnector + Send + Sync>;

/// The connector handle passed to the selected host's mount driver.
#[cfg(target_arch = "wasm32")]
pub type ConfiguredConnector = Arc<dyn StorageConnector>;

/// Keeps a native record's lease alive during detached provider work.
pub type OwnershipGuard = Arc<dyn Send + Sync>;

/// Holds `guard` until this connector handle is released.
pub fn with_guard(
    connector: ConfiguredConnector,
    guard: impl Send + Sync + 'static,
) -> ConfiguredConnector {
    Arc::new(GuardedConnector {
        connector,
        _guard: guard,
    })
}

struct GuardedConnector<G> {
    connector: ConfiguredConnector,
    _guard: G,
}

#[async_trait::async_trait(?Send)]
impl<G> StorageConnector for GuardedConnector<G> {
    fn authorization(&self) -> Option<&dyn crate::domain::Authorization> {
        self.connector.authorization()
    }

    async fn connect(
        &self,
    ) -> Result<
        Box<dyn crate::domain::Storage>,
        crate::domain::ConnectStorageError,
    > {
        self.connector.connect().await
    }
}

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

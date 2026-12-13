use std::sync::Arc;

use super::get_default_driver_config::{
    NoDefaultDriver, get_default_driver_config,
};
use crate::domain::{Driver, StorageConnector};

/// Initializes the configured driver or the default driver.
pub fn init_driver(
    config: Option<&dyn DriverConfig>,
) -> Result<Box<dyn Driver<ConfiguredConnector>>, NoDefaultDriver> {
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

#[typetag::serde(tag = "type")]
pub trait DriverConfig: Send + Sync {
    fn init(&self) -> Box<dyn Driver<ConfiguredConnector>>;

    fn kind(&self) -> &'static str {
        std::any::type_name::<Self>()
    }
}

/// Driver config with a priority value to determine which is the default driver
/// configuration. The driver configuration with the highest priority will be
/// used by default when the mount does not specify any driver. Users of this
/// library can override the default driver by submitting a their own drivers
/// with a higher priority.
pub struct DefaultDriverConfig {
    pub priority: i32,
    pub config: &'static dyn DriverConfig,
}

inventory::collect!(DefaultDriverConfig);

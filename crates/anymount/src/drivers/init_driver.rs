use std::any::{Any, TypeId};

use super::get_default_driver_config::{
    NoDefaultDriver, get_default_driver_config,
};
use crate::domain::{Driver, DriverConfig};

/// Initializes the configured driver or the default driver.
///
/// # Errors
///
/// Returns an error if no default was registered or the chosen config has no
/// driver adapter.
pub fn init_driver(
    config: Option<&dyn DriverConfig>,
) -> Result<Box<dyn Driver>, DriverInitError> {
    let config = match config {
        Some(config) => config,
        None => get_default_driver_config()?,
    };
    let config_type = config.type_id();
    let adapter = inventory::iter::<DriverAdapter>
        .into_iter()
        .find(|adapter| (adapter.config_type)() == config_type)
        .ok_or_else(|| DriverInitError::UnregisteredAdapter {
            kind: config.kind(),
        })?;
    Ok((adapter.init)(config))
}

/// A driver could not be selected or initialized.
#[derive(Debug, thiserror::Error)]
pub enum DriverInitError {
    /// No default driver is available.
    #[error(transparent)]
    NoDefault(#[from] NoDefaultDriver),
    /// The chosen configuration has no registered driver adapter.
    #[error("no driver adapter is registered for {kind}")]
    UnregisteredAdapter { kind: &'static str },
}

/// Registers runtime construction for a concrete driver configuration.
#[derive(Debug)]
pub struct DriverAdapter {
    config_type: fn() -> TypeId,
    init: fn(&dyn DriverConfig) -> Box<dyn Driver>,
}

impl DriverAdapter {
    /// Binds saved settings to the concrete driver constructor.
    pub const fn new<C, D>() -> Self
    where
        C: DriverConfig,
        D: Driver + for<'a> From<&'a C> + 'static,
    {
        Self {
            config_type: TypeId::of::<C>,
            init: |config| {
                let config = (config as &dyn Any)
                    .downcast_ref::<C>()
                    .expect("driver adapter config type matches");
                Box::new(D::from(config))
            },
        }
    }
}

inventory::collect!(DriverAdapter);

/// Registers a default candidate; the highest priority wins.
pub struct DefaultDriverConfig {
    pub priority: i32,
    pub config: &'static dyn DriverConfig,
}

inventory::collect!(DefaultDriverConfig);

use std::{rc::Rc, sync::Arc};

use super::get_default_driver_config::{
    NoDefaultDriver, get_default_driver_config,
};
use crate::domain::{ConnectStorageError, Driver, StorageConnector};

/// Initializes the configured driver or the default driver.
pub fn init_driver(
    config: Option<&dyn DriverConfig>,
) -> Result<Box<dyn Driver<OpenConnector>>, NoDefaultDriver> {
    let config = match config {
        Some(config) => config,
        None => get_default_driver_config()?,
    };
    Ok(config.init())
}

/// Creates the connector on the driver's owning executor.
pub type OpenConnector =
    Box<dyn FnOnce() -> Result<OpenedConnector, ConnectStorageError> + Send>;

pub struct OpenedConnector {
    pub connector: Rc<dyn StorageConnector>,
    pub observe: Option<
        Box<
            dyn FnOnce(
                Rc<dyn StorageConnector>,
                futures::channel::oneshot::Receiver<()>,
            )
                -> futures::future::LocalBoxFuture<'static, ()>,
        >,
    >,
}

/// Keeps a native record's lease alive during detached provider work.
pub type OwnershipGuard = Arc<dyn Send + Sync>;

/// Holds `guard` until this connector handle is released.
pub fn with_guard(
    connector: Rc<dyn StorageConnector>,
    guard: OwnershipGuard,
) -> Rc<dyn StorageConnector> {
    Rc::new(GuardedConnector {
        connector,
        _guard: guard,
    })
}

struct GuardedConnector {
    connector: Rc<dyn StorageConnector>,
    _guard: OwnershipGuard,
}

#[async_trait::async_trait(?Send)]
impl StorageConnector for GuardedConnector {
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

#[typetag::serde(tag = "type")]
pub trait DriverConfig: Send + Sync {
    fn init(&self) -> Box<dyn Driver<OpenConnector>>;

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

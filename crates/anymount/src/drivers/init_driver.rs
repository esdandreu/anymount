use std::{
    any::{Any, TypeId},
    rc::Rc,
    sync::Arc,
};

use super::get_default_driver_config::{
    NoDefaultDriver, get_default_driver_config,
};
use crate::domain::{
    ConnectStorageError, Driver, DriverConfig, StorageConnector,
};

/// Initializes the configured driver or the default driver.
///
/// # Errors
///
/// Returns an error if no default was registered or the chosen config has no
/// driver adapter.
pub fn init_driver(
    config: Option<&dyn DriverConfig>,
    open: OpenConnector,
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
    Ok((adapter.init)(config, open))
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

/// Builds a driver from its saved configuration.
pub trait DriverProvider: DriverConfig {
    /// Initializes a driver that opens storage when mounted.
    fn init(&self, open: OpenConnector) -> Box<dyn Driver>;
}

/// Registers runtime construction for a concrete driver configuration.
#[derive(Debug)]
pub struct DriverAdapter {
    config_type: fn() -> TypeId,
    init: fn(&dyn DriverConfig, OpenConnector) -> Box<dyn Driver>,
}

impl DriverAdapter {
    /// Binds the configuration type to its driver provider.
    pub const fn new<C: DriverProvider>() -> Self {
        Self {
            config_type: TypeId::of::<C>,
            init: |config, open| {
                (config as &dyn Any)
                    .downcast_ref::<C>()
                    .expect("driver adapter config type matches")
                    .init(open)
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

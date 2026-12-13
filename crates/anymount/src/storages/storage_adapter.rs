use std::{
    any::{Any, TypeId},
    rc::Rc,
};

use crate::{
    domain::{AuthorizationError, StorageConfig, StorageConnector},
    drivers::OwnershipGuard,
};

/// Supplies runtime behavior for a saved storage configuration.
pub trait StorageProvider: StorageConfig {
    /// Creates a connector with independent live state for a saved record.
    ///
    /// Use the same host-selected `identity` when resuming authorization.
    /// Clone the handle rather than creating another connector to share state.
    /// Retain `ownership` during detached work that uses the record.
    ///
    /// # Errors
    ///
    /// Returns a setup error when the provider cannot use this configuration.
    fn create_connector(
        &self,
        identity: String,
        ownership: Option<OwnershipGuard>,
    ) -> Result<Rc<dyn StorageConnector>, AuthorizationError>;
}

type CreateConnector =
    fn(
        &dyn Any,
        String,
        Option<OwnershipGuard>,
    ) -> Result<Rc<dyn StorageConnector>, AuthorizationError>;

/// Binds a saved storage config type to its provider.
#[derive(Debug)]
pub struct StorageAdapter {
    type_id: TypeId,
    create_connector: CreateConnector,
}

impl StorageAdapter {
    /// Creates an adapter registration for use with `inventory::submit!`.
    pub const fn new<T: StorageProvider>() -> Self {
        Self {
            type_id: TypeId::of::<T>(),
            create_connector: |config, identity, ownership| {
                let config =
                    config.downcast_ref::<T>().expect("adapter type matches");
                config.create_connector(identity, ownership)
            },
        }
    }
}

inventory::collect!(StorageAdapter);

/// Creates a connector through the registered storage provider.
///
/// # Errors
///
/// Returns a setup error if no adapter is registered for the configuration type,
/// or propagates a provider error.
pub fn create_connector(
    config: &dyn StorageConfig,
    identity: String,
    ownership: Option<OwnershipGuard>,
) -> Result<Rc<dyn StorageConnector>, AuthorizationError> {
    let config: &dyn Any = config;
    let type_id = config.type_id();
    let adapter = inventory::iter::<StorageAdapter>
        .into_iter()
        .find(|adapter| adapter.type_id == type_id)
        .ok_or(AuthorizationError::Setup)?;
    (adapter.create_connector)(config, identity, ownership)
}

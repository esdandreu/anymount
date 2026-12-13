use std::{
    any::{Any, TypeId},
    rc::Rc,
};

use crate::domain::{ConnectStorageError, StorageConfig, StorageConnector};

use super::{AuthStorageError, StartedAuthorization};

/// Supplies runtime behavior for a saved storage configuration.
pub trait StorageProvider: StorageConfig {
    /// Creates a connector for the host's stable record `identity`.
    ///
    /// Clone the returned handle rather than creating another connector to
    /// share live state.
    fn create_connector(&self, identity: String) -> Rc<dyn StorageConnector>;

    /// Starts authorization for this storage configuration.
    ///
    /// # Errors
    ///
    /// Returns an error when authorization cannot be started.
    fn start_authorization(
        self: Box<Self>,
    ) -> Result<Box<dyn StartedAuthorization>, AuthStorageError> {
        Err(AuthStorageError::NotImplemented { kind: self.kind() })
    }
}

type CreateConnector = fn(&dyn Any, String) -> Rc<dyn StorageConnector>;
type StartAuthorization =
    fn(Box<dyn Any>) -> Result<Box<dyn StartedAuthorization>, AuthStorageError>;

/// Binds a saved storage config type to its provider.
#[derive(Debug)]
pub struct StorageAdapter {
    type_id: TypeId,
    create_connector: CreateConnector,
    start_authorization: StartAuthorization,
}

impl StorageAdapter {
    /// Creates an adapter registration for use with `inventory::submit!`.
    pub const fn new<T: StorageProvider>() -> Self {
        Self {
            type_id: TypeId::of::<T>(),
            create_connector: |config, identity| {
                let config =
                    config.downcast_ref::<T>().expect("adapter type matches");
                config.create_connector(identity)
            },
            start_authorization: |config| {
                let config =
                    config.downcast::<T>().expect("adapter type matches");
                config.start_authorization()
            },
        }
    }
}

inventory::collect!(StorageAdapter);

fn find_adapter(config: &dyn Any) -> Option<&'static StorageAdapter> {
    let type_id = config.type_id();
    inventory::iter::<StorageAdapter>
        .into_iter()
        .find(|adapter| adapter.type_id == type_id)
}

/// Creates a connector through the registered storage provider.
///
/// # Errors
///
/// Returns an error if no adapter is registered for the configuration type.
pub fn create_connector(
    config: &dyn StorageConfig,
    identity: String,
) -> Result<Rc<dyn StorageConnector>, ConnectStorageError> {
    let adapter =
        find_adapter(config).ok_or_else(|| ConnectStorageError::Failed {
            kind: config.kind(),
            message: "no storage adapter is registered".into(),
        })?;
    Ok((adapter.create_connector)(config, identity))
}

/// Starts authorization through the registered storage provider.
///
/// # Errors
///
/// Returns an error if authorization is unsupported or cannot start.
pub fn start_authorization(
    config: Box<dyn StorageConfig>,
) -> Result<Box<dyn StartedAuthorization>, AuthStorageError> {
    let adapter = find_adapter(config.as_ref()).ok_or_else(|| {
        AuthStorageError::NotImplemented {
            kind: config.kind(),
        }
    })?;
    (adapter.start_authorization)(config)
}

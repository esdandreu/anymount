mod started_authorization;

pub use started_authorization::{AuthStorageError, StartedAuthorization};

use crate::drivers::{OpenConnector, OwnershipGuard, with_guard};
use std::{fmt, path::PathBuf, sync::Arc};

use crate::domain::{
    AuthorizationError, ConfigMetadata, ConnectStorageError, StorageConnector,
};
use crate::drivers::DriverConfig;
use std::{
    cell::{OnceCell, RefCell},
    rc::Rc,
};

pub struct Config {
    pub mount: MountConfig,
    pub driver: Option<Box<dyn DriverConfig>>,
}

pub struct MountConfig {
    pub name: String,
    pub path: PathBuf,
    pub storage: Box<dyn StorageConfig>,
}

#[typetag::serde(tag = "type")]
pub trait StorageConfig: dyn_clone::DynClone + Send + Sync {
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

    fn validate(&self) -> Result<(), AuthorizationError> {
        Ok(())
    }

    fn kind(&self) -> &'static str {
        std::any::type_name::<Self>()
    }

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

dyn_clone::clone_trait_object!(StorageConfig);

impl From<Config> for ConfigMetadata {
    fn from(config: Config) -> Self {
        Self {
            name: config.mount.name,
            path: config.mount.path,
            storage_type: config.mount.storage.kind().to_owned(),
        }
    }
}

pub struct ConfigRecordId {
    _lease: OwnershipGuard,
}

impl fmt::Debug for ConfigRecordId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ConfigRecordId")
    }
}

/// Pairs a saved configuration with one local connector creation.
pub struct LoadedConfig {
    config: Config,
    open: RefCell<Option<OpenConnector>>,
    local: OnceCell<Rc<dyn StorageConnector>>,
    record_id: Option<Arc<ConfigRecordId>>,
}

impl fmt::Debug for LoadedConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoadedConfig")
            .field("metadata", &self.metadata())
            .finish_non_exhaustive()
    }
}

impl LoadedConfig {
    pub fn new(
        config: Config,
        identity: String,
    ) -> Result<Self, AuthorizationError> {
        Self::prepare(config, identity, None)
    }

    pub fn new_owned(
        config: Config,
        identity: String,
        guard: OwnershipGuard,
    ) -> Result<Self, AuthorizationError> {
        Self::prepare(config, identity, Some(guard))
    }

    fn prepare(
        config: Config,
        identity: String,
        guard: Option<OwnershipGuard>,
    ) -> Result<Self, AuthorizationError> {
        config.mount.storage.validate()?;
        let storage = config.mount.storage.clone();
        let lease = guard.clone();
        let kind = storage.kind();
        let open = Box::new(move || {
            let connector =
                storage.create_connector(identity, lease).map_err(|error| {
                    ConnectStorageError::Failed {
                        kind,
                        message: error.to_string(),
                    }
                })?;
            Ok(crate::drivers::OpenedConnector {
                connector,
                observe: None,
            })
        });
        Ok(Self::with_open(config, open, guard))
    }

    #[cfg(test)]
    pub fn new_owned_for_test(
        config: Config,
        open: OpenConnector,
        guard: OwnershipGuard,
    ) -> Self {
        Self::with_open(config, open, Some(guard))
    }

    fn with_open(
        config: Config,
        open: OpenConnector,
        guard: Option<OwnershipGuard>,
    ) -> Self {
        let record_id = guard.as_ref().map(|lease| {
            Arc::new(ConfigRecordId {
                _lease: Arc::clone(lease),
            })
        });
        let open: OpenConnector = Box::new(move || {
            let mut opened = open()?;
            if let Some(lease) = guard {
                opened.connector = with_guard(opened.connector, lease);
            }
            Ok(opened)
        });
        Self {
            config,
            open: RefCell::new(Some(open)),
            local: OnceCell::new(),
            record_id,
        }
    }

    #[cfg(test)]
    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn metadata(&self) -> ConfigMetadata {
        ConfigMetadata {
            name: self.config.mount.name.clone(),
            path: self.config.mount.path.clone(),
            storage_type: self.config.mount.storage.kind().to_owned(),
        }
    }

    /// Transfers the unopened connector to the mount's owning executor.
    pub fn take_mount_connector(
        &self,
    ) -> Result<OpenConnector, ConnectStorageError> {
        let owned = self.record_id.is_some();
        let open = self.take_open()?;
        Ok(Box::new(move || {
            let opened = open()?;
            if !owned && opened.connector.authorization().is_some() {
                return Err(ConnectStorageError::CredentialPersistenceRequired);
            }
            Ok(opened)
        }))
    }

    pub async fn mount(
        &self,
    ) -> Result<Box<dyn crate::domain::Mount>, crate::mount::MountError> {
        let driver = self.create_driver()?;
        let open = self
            .take_mount_connector()
            .map_err(crate::domain::MountError::from)?;
        let open: OpenConnector = Box::new(move || {
            let opened = open()?;
            if opened.connector.authorization().is_some() {
                return Err(ConnectStorageError::CredentialPersistenceRequired);
            }
            Ok(opened)
        });
        driver
            .mount(&self.metadata(), open)
            .await
            .map_err(crate::mount::MountError::from)
    }

    pub fn create_driver(
        &self,
    ) -> Result<
        Box<dyn crate::domain::Driver<OpenConnector>>,
        crate::drivers::NoDefaultDriver,
    > {
        crate::drivers::init_driver(self.config.driver.as_deref())
    }

    /// Opens the connector locally for standalone sign-in.
    pub fn connector(
        &self,
    ) -> Result<&Rc<dyn StorageConnector>, ConnectStorageError> {
        if let Some(local) = self.local.get() {
            return Ok(local);
        }
        let opened = self.take_open()?()?;
        Ok(self.local.get_or_init(|| opened.connector))
    }

    fn take_open(&self) -> Result<OpenConnector, ConnectStorageError> {
        self.open.borrow_mut().take().ok_or_else(|| {
            ConnectStorageError::Failed {
                kind: self.config.mount.storage.kind(),
                message: "record was already opened".to_owned(),
            }
        })
    }

    pub fn record_id(&self) -> Option<&Arc<ConfigRecordId>> {
        self.record_id.as_ref()
    }

    #[cfg(test)]
    pub fn with_test_driver(mut self, driver: Box<dyn DriverConfig>) -> Self {
        self.config.driver = Some(driver);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::StorageConfig;
    use crate::domain::ConnectStorageError;

    #[tokio::test(flavor = "current_thread")]
    async fn storage_config_round_trip_preserves_connector_settings() {
        let config: Box<dyn StorageConfig> = toml::from_str(
            "type = \"cannot-connect\"\nerror_message = \"configured failure\"",
        )
        .expect("deserialize storage config");

        let serialized =
            toml::to_string(&config).expect("serialize storage config");
        let restored: Box<dyn StorageConfig> = toml::from_str(&serialized)
            .expect("deserialize serialized storage config");
        let cloned = restored.clone();
        drop(restored);
        assert_eq!(
            toml::to_string(&cloned).expect("serialize cloned storage config"),
            serialized
        );
        let connector = cloned
            .create_connector("fixture".to_owned(), None)
            .expect("create connector");
        assert!(matches!(
            connector.connect().await,
            Err(ConnectStorageError::Failed { message, .. }) if message == "configured failure"
        ));
    }
}

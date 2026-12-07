use std::{
    fmt,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use super::{
    AuthStorageError, AuthorizationError, CredentialUpdate, DriverConfig,
    StartedAuthorization, StorageConnector,
};
#[cfg(any(not(target_arch = "wasm32"), test))]
use super::{Authorization, ConnectStorageError, Storage};
use crate::drivers::oauth::{RuntimeBounds, SAVED_MOUNT_REQUIRES_OWNERSHIP};

#[cfg(any(not(target_arch = "wasm32"), test))]
struct OwnedConnector<G> {
    inner: Arc<dyn StorageConnector>,
    _guard: G,
}

#[cfg(any(not(target_arch = "wasm32"), test))]
#[async_trait::async_trait(?Send)]
impl<G: RuntimeBounds> StorageConnector for OwnedConnector<G> {
    fn authorization(&self) -> Option<&dyn Authorization> {
        self.inner.authorization()
    }

    async fn connect(&self) -> Result<Box<dyn Storage>, ConnectStorageError> {
        self.inner.connect().await
    }
}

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
    ///
    /// # Errors
    ///
    /// Returns a setup error when the provider cannot use this configuration.
    fn create_connector(
        &self,
        identity: String,
    ) -> Result<Arc<dyn StorageConnector>, AuthorizationError>;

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigMetadata {
    pub name: String,
    pub path: PathBuf,
    pub storage_type: String,
}

impl From<Config> for ConfigMetadata {
    fn from(config: Config) -> Self {
        Self {
            name: config.mount.name,
            path: config.mount.path,
            storage_type: config.mount.storage.kind().to_owned(),
        }
    }
}

/// An opaque identity for one loaded record within its repository.
pub struct ConfigRecordId {
    _guard: Option<Arc<dyn RuntimeBounds>>,
    connector: Mutex<Arc<dyn StorageConnector>>,
}

impl fmt::Debug for ConfigRecordId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ConfigRecordId")
    }
}

impl ConfigRecordId {
    /// Returns this record's latest changed credentials.
    pub fn credential_snapshot(
        &self,
        after_generation: u64,
    ) -> Option<CredentialUpdate> {
        self.connector
            .lock()
            .expect("record connector")
            .authorization()
            .and_then(|auth| auth.credential_snapshot(after_generation))
    }
}

/// A saved configuration paired with its live storage connector.
///
/// ```compile_fail
/// use anymount::{Config, LoadedConfig};
///
/// fn replace(record: &mut LoadedConfig, config: Config) {
///     record.config = config;
/// }
/// ```
///
/// ```compile_fail
/// use anymount::{LoadedConfig, domain::StorageConnector};
/// use std::sync::Arc;
///
/// fn replace(record: &mut LoadedConfig, connector: Arc<dyn StorageConnector>) {
///     record.connector = connector;
/// }
/// ```
///
/// ```compile_fail
/// use anymount::{LoadedConfig, domain::ConfigRecordId};
/// use std::sync::Arc;
///
/// fn replace(record: &mut LoadedConfig, id: Arc<ConfigRecordId>) {
///     record.record_id = Some(id);
/// }
/// ```
pub struct LoadedConfig {
    config: Config,
    connector: Arc<dyn StorageConnector>,
    record_id: Option<Arc<ConfigRecordId>>,
}

impl fmt::Debug for LoadedConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoadedConfig")
            .field("record_id", &self.record_id)
            .finish_non_exhaustive()
    }
}

impl LoadedConfig {
    /// Creates a connector without modifying the saved configuration.
    ///
    /// # Errors
    ///
    /// Propagates provider setup errors from connector creation.
    pub fn new(
        config: Config,
        identity: String,
    ) -> Result<Self, AuthorizationError> {
        let connector = config.mount.storage.create_connector(identity)?;
        Ok(Self {
            config,
            connector,
            record_id: None,
        })
    }

    /// Creates a record with a fresh identity and an ownership guard.
    ///
    /// # Errors
    ///
    /// Propagates provider setup errors from connector creation.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn new_owned(
        config: Config,
        identity: String,
        guard: Arc<crate::config_dir::ConfigOwnership>,
    ) -> Result<Self, AuthorizationError> {
        let mut record = Self::new(config, identity)?;
        let guard: Arc<dyn RuntimeBounds> = guard;
        record.connector.retain_ownership(Arc::clone(&guard));
        record.connector = Arc::new(OwnedConnector {
            inner: Arc::clone(&record.connector),
            _guard: Arc::clone(&guard),
        });
        record.record_id = Some(Arc::new(ConfigRecordId {
            _guard: Some(guard),
            connector: Mutex::new(Arc::clone(&record.connector)),
        }));
        Ok(record)
    }

    /// Returns the saved configuration.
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

    pub fn ensure_mount_ownership(
        &self,
    ) -> Result<(), crate::mount::MountError> {
        if SAVED_MOUNT_REQUIRES_OWNERSHIP
            && self.record_id.is_none()
            && self.connector.authorization().is_some()
        {
            return Err(crate::mount::MountError::Unowned);
        }
        Ok(())
    }

    pub async fn mount(
        &self,
    ) -> Result<Box<dyn super::Mount>, crate::mount::MountError> {
        self.mount_using(Arc::clone(&self.connector)).await
    }

    /// Mounts while retaining a guard until the driver releases its connector.
    ///
    /// # Errors
    ///
    /// Returns a driver selection or mount error.
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn mount_with_guard(
        &self,
        guard: impl RuntimeBounds + 'static,
    ) -> Result<Box<dyn super::Mount>, crate::mount::MountError> {
        self.mount_using(Arc::new(OwnedConnector {
            inner: Arc::clone(&self.connector),
            _guard: guard,
        }))
        .await
    }

    async fn mount_using(
        &self,
        connector: Arc<dyn StorageConnector>,
    ) -> Result<Box<dyn super::Mount>, crate::mount::MountError> {
        self.ensure_mount_ownership()?;
        let driver =
            crate::drivers::init_driver(self.config.driver.as_deref())?;
        driver
            .mount(&self.metadata(), connector)
            .await
            .map_err(crate::mount::MountError::from)
    }

    /// Returns the connector paired with the saved configuration.
    pub fn connector(&self) -> &Arc<dyn StorageConnector> {
        &self.connector
    }

    /// Returns the identity bound to this record, if owned.
    pub fn record_id(&self) -> Option<&Arc<ConfigRecordId>> {
        self.record_id.as_ref()
    }

    #[cfg(test)]
    pub fn with_test_connector(
        mut self,
        driver: Box<dyn DriverConfig>,
        connector: Arc<dyn StorageConnector>,
    ) -> Self {
        self.config.driver = Some(driver);
        self.connector = if let Some(guard) =
            self.record_id.as_ref().and_then(|id| id._guard.as_ref())
        {
            connector.retain_ownership(Arc::clone(guard));
            Arc::new(OwnedConnector {
                inner: connector,
                _guard: Arc::clone(guard),
            })
        } else {
            connector
        };
        if let Some(id) = &self.record_id {
            *id.connector.lock().expect("record connector") =
                Arc::clone(&self.connector);
        }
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
            .create_connector("fixture".to_owned())
            .expect("create connector");
        assert!(matches!(
            connector.connect().await,
            Err(ConnectStorageError::Failed { message, .. }) if message == "configured failure"
        ));
    }
}

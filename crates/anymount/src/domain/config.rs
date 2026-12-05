use std::{
    fmt,
    path::PathBuf,
    sync::{Arc, Mutex},
};

#[cfg(any(not(target_arch = "wasm32"), test))]
use super::{Authorization, ConnectStorageError, Storage};
use super::{
    AuthorizationError, CredentialUpdate, DriverConfig, StorageConfig,
    StorageConnector,
};
use crate::drivers::oauth::RuntimeBounds;
use async_trait::async_trait;

#[cfg(any(not(target_arch = "wasm32"), test))]
struct OwnedConnector {
    inner: Arc<dyn StorageConnector>,
    _guard: Arc<dyn RuntimeBounds>,
}

#[cfg(any(not(target_arch = "wasm32"), test))]
#[async_trait(?Send)]
impl StorageConnector for OwnedConnector {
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
        if crate::drivers::SAVED_MOUNT_REQUIRES_OWNERSHIP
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
        self.ensure_mount_ownership()?;
        let driver =
            crate::drivers::init_driver(self.config.driver.as_deref())?;
        driver
            .mount(&self.metadata(), Arc::clone(&self.connector))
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

#[async_trait(?Send)]
pub trait ConfigRepository: RuntimeBounds {
    fn list(&self) -> Box<dyn Iterator<Item = ConfigMetadata> + '_>;

    fn find(&self, name: &str) -> Result<LoadedConfig, ConfigLookupError>;

    /// Persists this record's latest credentials after the supplied generation.
    ///
    /// Concurrent saves for the same loaded record must be serialized, even
    /// if an awaiting caller is canceled. An already committed generation
    /// supersedes requests for the same or an older generation.
    ///
    /// # Errors
    ///
    /// Returns an error if the record is unknown or the update fails to save.
    async fn save_credentials(
        &self,
        record_id: &ConfigRecordId,
        after_generation: u64,
    ) -> Result<Option<u64>, SaveCredentialsError>;
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigLookupError {
    #[error("configuration '{name}' was not found or is ambiguous")]
    NotFound { name: String },
    #[error("configuration is invalid")]
    Invalid,
    #[error("configuration is already owned by another session")]
    Busy,
    #[error("configuration ownership could not be established")]
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("could not save the latest credential configuration")]
pub struct SaveCredentialsError;
#[cfg(test)]
mod tests {
    use super::ConfigRepository;
    use crate::test_utils::mocks::TestConfigRepository;

    #[test]
    fn find_rejects_multiple_valid_records_with_the_same_name() {
        let repository =
            TestConfigRepository(vec![("demo", "/first"), ("demo", "/second")]);
        assert!(repository.find("demo").is_err());
        assert!(repository.find("missing").is_err());

        let repository = TestConfigRepository(vec![("demo", "/first")]);
        assert_eq!(
            repository.find("demo").unwrap().config().mount.path,
            std::path::Path::new("/first")
        );
    }
}

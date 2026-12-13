use crate::drivers::{ConfiguredConnector, OwnershipGuard, with_guard};
use std::{fmt, path::PathBuf, sync::Arc};

use crate::domain::{AuthorizationError, ConfigMetadata, CredentialUpdate};
use crate::drivers::DriverConfig;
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
    ) -> Result<ConfiguredConnector, AuthorizationError>;

    fn kind(&self) -> &'static str {
        std::any::type_name::<Self>()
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

/// An opaque identity for one loaded record within its repository.
pub struct ConfigRecordId {
    connector: ConfiguredConnector,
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
/// use anymount::{LoadedConfig, drivers::ConfiguredConnector};
///
/// fn replace(record: &mut LoadedConfig, connector: ConfiguredConnector) {
///     record.connector = connector;
/// }
/// ```
///
/// ```compile_fail
/// use anymount::{LoadedConfig, config::ConfigRecordId};
/// use std::sync::Arc;
///
/// fn replace(record: &mut LoadedConfig, id: Arc<ConfigRecordId>) {
///     record.record_id = Some(id);
/// }
/// ```
///
/// ```compile_fail
/// use anymount::{Config, LoadedConfig, drivers::ConfiguredConnector};
///
/// fn pair(config: Config, unrelated: ConfiguredConnector) {
///     LoadedConfig::new_owned(config, unrelated);
/// }
/// ```
pub struct LoadedConfig {
    config: Config,
    connector: ConfiguredConnector,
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
        let connector =
            config.mount.storage.create_connector(identity, None)?;
        Ok(Self {
            config,
            connector,
            record_id: None,
        })
    }

    /// Opens a connector under the repository's ownership guard.
    ///
    /// The guard must hold ownership of the saved record named by `identity`.
    ///
    /// # Errors
    ///
    /// Propagates provider setup errors from connector creation.
    pub fn new_owned(
        config: Config,
        identity: String,
        guard: OwnershipGuard,
    ) -> Result<Self, AuthorizationError> {
        let connector = config
            .mount
            .storage
            .create_connector(identity, Some(Arc::clone(&guard)))?;
        Ok(Self::with_owned_connector(config, connector, guard))
    }

    #[cfg(test)]
    pub fn new_owned_for_test(
        config: Config,
        connector: ConfiguredConnector,
        guard: OwnershipGuard,
    ) -> Self {
        Self::with_owned_connector(config, connector, guard)
    }

    fn with_owned_connector(
        config: Config,
        connector: ConfiguredConnector,
        guard: OwnershipGuard,
    ) -> Self {
        let connector = with_guard(connector, guard);
        let record_id = Some(Arc::new(ConfigRecordId {
            connector: Arc::clone(&connector),
        }));
        Self {
            config,
            connector,
            record_id,
        }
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
        if cfg!(not(target_arch = "wasm32"))
            && self.record_id.is_none()
            && self.connector.authorization().is_some()
        {
            return Err(crate::mount::MountError::Unowned);
        }
        Ok(())
    }

    pub async fn mount(
        &self,
    ) -> Result<Box<dyn crate::domain::Mount>, crate::mount::MountError> {
        self.ensure_mount_ownership()?;
        if cfg!(not(target_arch = "wasm32"))
            && self.connector.authorization().is_some()
        {
            return Err(crate::mount::MountError::RequiresCredentialWatch);
        }
        self.create_driver()?
            .mount(&self.metadata(), Arc::clone(&self.connector))
            .await
            .map_err(crate::mount::MountError::from)
    }

    /// Selects the configured driver or the platform default.
    ///
    /// # Errors
    ///
    /// Returns an error when the platform does not provide a default driver.
    pub fn create_driver(
        &self,
    ) -> Result<
        Box<dyn crate::domain::Driver<ConfiguredConnector>>,
        crate::drivers::NoDefaultDriver,
    > {
        crate::drivers::init_driver(self.config.driver.as_deref())
    }

    /// Returns the connector paired with the saved configuration.
    pub fn connector(&self) -> &ConfiguredConnector {
        &self.connector
    }

    /// Returns the identity bound to this record, if owned.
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

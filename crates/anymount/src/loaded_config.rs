use std::{
    cell::{OnceCell, RefCell},
    fmt,
    rc::Rc,
};

use crate::domain::OpenConnector;
use crate::{
    domain::{
        AuthorizationError, Config, ConfigMetadata, ConnectStorageError,
        StorageConnector,
    },
    drivers::{OwnershipGuard, with_guard},
};

/// Pairs a saved configuration with one local connector creation.
pub struct LoadedConfig {
    config: Config,
    open: RefCell<Option<OpenConnector>>,
    local: OnceCell<Rc<dyn StorageConnector>>,
    owned: bool,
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
            let connector = crate::storages::create_connector(
                storage.as_ref(),
                identity,
                lease,
            )
            .map_err(|error| ConnectStorageError::Failed {
                kind,
                message: error.to_string(),
            })?;
            Ok(connector)
        });
        Ok(Self::with_open(config, open, guard))
    }

    fn with_open(
        config: Config,
        open: OpenConnector,
        guard: Option<OwnershipGuard>,
    ) -> Self {
        let owned = guard.is_some();
        let open: OpenConnector = Box::new(move || {
            let connector = open()?;
            Ok(match guard {
                Some(lease) => with_guard(connector, lease),
                None => connector,
            })
        });
        Self {
            config,
            open: RefCell::new(Some(open)),
            local: OnceCell::new(),
            owned,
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
        let owned = self.owned;
        let open = self.take_open()?;
        Ok(Box::new(move || {
            let opened = open()?;
            if !owned && opened.authorization().is_some() {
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
        driver
            .mount(&self.metadata(), open)
            .await
            .map_err(crate::mount::MountError::from)
    }

    pub fn create_driver(
        &self,
    ) -> Result<Box<dyn crate::domain::Driver>, crate::drivers::DriverInitError>
    {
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
        Ok(self.local.get_or_init(|| opened))
    }

    fn take_open(&self) -> Result<OpenConnector, ConnectStorageError> {
        self.open.borrow_mut().take().ok_or_else(|| {
            ConnectStorageError::Failed {
                kind: self.config.mount.storage.kind(),
                message: "record was already opened".to_owned(),
            }
        })
    }
    #[cfg(test)]
    pub fn with_test_driver(
        mut self,
        driver: Box<dyn crate::domain::DriverConfig>,
    ) -> Self {
        self.config.driver = Some(driver);
        self
    }
}

#[cfg(test)]
mod tests {
    use crate::domain::ConnectStorageError;
    use crate::domain::StorageConfig;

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
        let connector = crate::storages::create_connector(
            cloned.as_ref(),
            "fixture".to_owned(),
            None,
        )
        .expect("create connector");
        assert!(matches!(
            connector.connect().await,
            Err(ConnectStorageError::Failed { message, .. }) if message == "configured failure"
        ));
    }
}

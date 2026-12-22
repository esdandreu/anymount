use std::{
    cell::{Cell, OnceCell},
    fmt,
    ops::Range,
    path::Path,
    rc::Rc,
    sync::Arc,
};

use async_trait::async_trait;
use futures::io::AsyncWrite;

use crate::{
    domain::{
        Authorization, AuthorizationError, Config, ConnectMountError,
        ConnectStorageError, DirStream, DisconnectMountError, Mount,
        MountConfig, ReadDirError, ReadFileAtError, StartWriteFileError,
        Storage, StorageConfig, StorageConnector, StoragePath,
        UnregisterMountError, WriteFileSession,
    },
    drivers::{NoDefaultDriver, init_driver},
    mount::MountError,
};

pub type OwnershipGuard = Arc<dyn Send + Sync>;

/// Owns saved settings and the lease for one record opening.
pub struct LoadedConfig {
    config: Config,
    identity: String,
    lease: Option<OwnershipGuard>,
    opened: Cell<bool>,
    local: OnceCell<Rc<dyn StorageConnector>>,
}

impl fmt::Debug for LoadedConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mount = &self.config.mount;
        f.debug_struct("LoadedConfig")
            .field("name", &mount.name)
            .field("path", &mount.path)
            .field("storage_type", &mount.storage.kind())
            .finish_non_exhaustive()
    }
}

impl LoadedConfig {
    pub fn new(
        config: Config,
        identity: String,
    ) -> Result<Self, AuthorizationError> {
        config.mount.storage.validate()?;
        Ok(Self {
            config,
            identity,
            lease: None,
            opened: Cell::new(false),
            local: OnceCell::new(),
        })
    }

    pub fn new_owned(
        config: Config,
        identity: String,
        lease: OwnershipGuard,
    ) -> Result<Self, AuthorizationError> {
        Ok(Self {
            lease: Some(lease),
            ..Self::new(config, identity)?
        })
    }

    /// Borrows the saved settings for this record opening.
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Opens the connector locally for standalone sign-in.
    ///
    /// # Errors
    ///
    /// Returns an error if this record was already opened for mounting.
    pub fn connector(
        &self,
    ) -> Result<&Rc<dyn StorageConnector>, ConnectStorageError> {
        if let Some(connector) = self.local.get() {
            return Ok(connector);
        }
        self.claim()?;
        Ok(self.local.get_or_init(|| {
            let connector = self
                .config
                .mount
                .storage
                .create_connector(self.identity.clone());
            match &self.lease {
                Some(lease) => Rc::new(RecordConnector {
                    connector: connector.into(),
                    lease: Some(Arc::clone(lease)),
                    mounting: false,
                }),
                None => connector.into(),
            }
        }))
    }

    /// Mounts the record on the configured driver.
    ///
    /// # Errors
    ///
    /// Returns an error if the record was already opened or the mount fails.
    pub async fn mount(&self) -> Result<Box<dyn Mount>, MountError> {
        let driver = self.create_driver()?;
        self.claim().map_err(crate::domain::MountError::from)?;
        let config = MountConfig {
            name: self.config.mount.name.clone(),
            path: self.config.mount.path.clone(),
            storage: Box::new(MountStorageConfig {
                storage: self.config.mount.storage.clone().into(),
                identity: self.identity.clone(),
                lease: self.lease.clone(),
            }),
        };
        let mount = driver.mount(&config).await?;
        Ok(match &self.lease {
            Some(lease) => Box::new(OwnedMount {
                mount,
                _lease: Arc::clone(lease),
            }),
            None => mount,
        })
    }

    pub fn create_driver(
        &self,
    ) -> Result<Box<dyn crate::domain::Driver>, NoDefaultDriver> {
        init_driver(self.config.driver.as_deref())
    }

    fn claim(&self) -> Result<(), ConnectStorageError> {
        if self.opened.replace(true) {
            return Err(ConnectStorageError::Failed {
                kind: self.config.mount.storage.kind(),
                message: "record was already opened".to_owned(),
            });
        }
        Ok(())
    }
}

#[derive(Clone)]
struct MountStorageConfig {
    storage: Arc<dyn StorageConfig>,
    identity: String,
    lease: Option<OwnershipGuard>,
}

impl serde::Serialize for MountStorageConfig {
    fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
        Err(serde::ser::Error::custom(
            "mount-local settings cannot be saved",
        ))
    }
}

#[typetag::serialize]
impl StorageConfig for MountStorageConfig {
    // Satisfy the trait without registering mount-local settings for deserialization.
    fn typetag_deserialize(&self) {}

    fn create_connector(&self, _: String) -> Box<dyn StorageConnector> {
        Box::new(RecordConnector {
            connector: self
                .storage
                .create_connector(self.identity.clone())
                .into(),
            lease: self.lease.clone(),
            mounting: true,
        })
    }

    fn kind(&self) -> &'static str {
        self.storage.kind()
    }
}

struct RecordConnector {
    connector: Rc<dyn StorageConnector>,
    lease: Option<OwnershipGuard>,
    mounting: bool,
}

#[async_trait(?Send)]
impl StorageConnector for RecordConnector {
    fn authorization(&self) -> Option<&dyn Authorization> {
        self.connector.authorization()
    }

    async fn connect(&self) -> Result<Box<dyn Storage>, ConnectStorageError> {
        if self.mounting
            && self.lease.is_none()
            && self.authorization().is_some()
        {
            return Err(ConnectStorageError::CredentialPersistenceRequired);
        }
        let storage = self.connector.connect().await?;
        Ok(match &self.lease {
            Some(lease) => Box::new(RecordStorage {
                storage,
                _connector: Rc::clone(&self.connector),
                _lease: Arc::clone(lease),
            }),
            None => storage,
        })
    }
}

struct RecordStorage {
    storage: Box<dyn Storage>,
    _connector: Rc<dyn StorageConnector>,
    _lease: OwnershipGuard,
}

#[async_trait(?Send)]
impl Storage for RecordStorage {
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        self.storage.as_any()
    }

    async fn read_dir(
        &self,
        path: StoragePath,
    ) -> Result<DirStream, ReadDirError> {
        self.storage.read_dir(path).await
    }

    async fn read_file_at(
        &self,
        path: StoragePath,
        writer: &mut (dyn AsyncWrite + Unpin),
        range: Range<u64>,
    ) -> Result<u64, ReadFileAtError> {
        self.storage.read_file_at(path, writer, range).await
    }

    async fn start_write_file(
        &self,
        path: StoragePath,
    ) -> Result<Box<dyn WriteFileSession + '_>, StartWriteFileError> {
        self.storage.start_write_file(path).await
    }
}

struct OwnedMount {
    mount: Box<dyn Mount>,
    _lease: OwnershipGuard,
}

#[async_trait(?Send)]
impl Mount for OwnedMount {
    fn name(&self) -> &str {
        self.mount.name()
    }

    fn root(&self) -> &Path {
        self.mount.root()
    }

    fn is_connected(&self) -> bool {
        self.mount.is_connected()
    }

    async fn connect(&self) -> Result<(), ConnectMountError> {
        self.mount.connect().await
    }

    async fn disconnect(&self) -> Result<(), DisconnectMountError> {
        self.mount.disconnect().await
    }

    async fn unregister(&self) -> Result<(), UnregisterMountError> {
        self.mount.unregister().await
    }
}

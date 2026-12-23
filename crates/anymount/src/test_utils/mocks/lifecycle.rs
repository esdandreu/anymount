use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use async_trait::async_trait;
use futures::channel::oneshot;

use crate::{
    config_repositories::{
        CredentialBinding, ManagedConfigRepository, OpenConfigError,
    },
    domain::{
        Config, ConfigLookupError, ConfigRepository, ConfigUpdate,
        ConfigUpdateError, ConnectMountError, ConnectorObservation,
        DisconnectMountError, Driver, DriverConfig, Mount, MountConfig,
        MountError, UnregisterMountError,
    },
};

pub struct EmptyRepository;

#[async_trait(?Send)]
impl ConfigRepository for EmptyRepository {
    fn list(&self) -> Box<dyn Iterator<Item = Config> + '_> {
        Box::new(std::iter::empty())
    }

    fn find(&self, name: &str) -> Result<Config, ConfigLookupError> {
        Err(ConfigLookupError::NotFound {
            name: name.to_owned(),
        })
    }

    async fn update(
        &self,
        _name: &str,
        _update: ConfigUpdate,
    ) -> Result<(), ConfigUpdateError> {
        Err(ConfigUpdateError::Failed)
    }
}

#[async_trait(?Send)]
impl ManagedConfigRepository for EmptyRepository {
    async fn open_credentials(
        &self,
        _name: &str,
    ) -> Result<(Config, Arc<dyn CredentialBinding>), OpenConfigError> {
        Err(OpenConfigError::Unsupported)
    }
}

#[derive(Default)]
pub struct LifecycleRepository {
    pub unregisters: Arc<AtomicUsize>,
}

fn config(name: &str, unregisters: Arc<AtomicUsize>) -> Config {
    Config {
        mount: MountConfig {
            name: name.to_owned(),
            path: PathBuf::from("/test"),
            storage: Box::new(super::EmptyStorageConfig),
        },
        driver: Some(Box::new(LifecycleDriverConfig { unregisters })),
    }
}

#[async_trait(?Send)]
impl ConfigRepository for LifecycleRepository {
    fn list(&self) -> Box<dyn Iterator<Item = Config> + '_> {
        Box::new(std::iter::once(config(
            "test",
            Arc::clone(&self.unregisters),
        )))
    }

    fn find(&self, name: &str) -> Result<Config, ConfigLookupError> {
        Ok(config(name, Arc::clone(&self.unregisters)))
    }

    async fn update(
        &self,
        _name: &str,
        _update: ConfigUpdate,
    ) -> Result<(), ConfigUpdateError> {
        Ok(())
    }
}

#[async_trait(?Send)]
impl ManagedConfigRepository for LifecycleRepository {
    async fn open_credentials(
        &self,
        name: &str,
    ) -> Result<(Config, Arc<dyn CredentialBinding>), OpenConfigError> {
        Ok((
            config(name, Arc::clone(&self.unregisters)),
            Arc::new(super::FakeCredentialBinding::default()),
        ))
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct LifecycleDriverConfig {
    #[serde(skip)]
    unregisters: Arc<AtomicUsize>,
}

#[typetag::serde(name = "lifecycle-test")]
impl DriverConfig for LifecycleDriverConfig {
    fn init(&self) -> Box<dyn Driver> {
        Box::new(LifecycleDriver(Arc::clone(&self.unregisters)))
    }
}

struct LifecycleDriver(Arc<AtomicUsize>);

#[async_trait(?Send)]
impl Driver for LifecycleDriver {
    async fn mount(
        &self,
        _config: &MountConfig,
    ) -> Result<Box<dyn Mount>, MountError> {
        unreachable!("observation is required")
    }

    async fn mount_with_observer(
        &self,
        _config: &MountConfig,
        observer: ConnectorObservation,
    ) -> Result<Box<dyn Mount>, MountError> {
        let mount = Rc::new(LifecycleMount {
            total_unregisters: Some(Arc::clone(&self.0)),
            ..LifecycleMount::default()
        });
        let (stop, stopped) = oneshot::channel();
        *mount.stopped.borrow_mut() = Some(stop);
        tokio::task::spawn_local(async move {
            observer.observe(&super::EmptyStorageConfig, stopped).await;
        });
        Ok(Box::new(mount))
    }

    async fn unmount(&self, _name: &str) -> Result<(), MountError> {
        Ok(())
    }
}

#[derive(Default)]
pub struct LifecycleMount {
    pub disconnects: Cell<usize>,
    pub unregisters: Cell<usize>,
    pub fail_unregister: Cell<bool>,
    pub fail_disconnect: Cell<bool>,
    pub total_unregisters: Option<Arc<AtomicUsize>>,
    pub stopped: RefCell<Option<oneshot::Sender<()>>>,
}

#[async_trait(?Send)]
impl Mount for Rc<LifecycleMount> {
    fn name(&self) -> &str {
        "test"
    }
    fn root(&self) -> &Path {
        Path::new("/test")
    }
    fn is_connected(&self) -> bool {
        true
    }

    async fn connect(&self) -> Result<(), ConnectMountError> {
        Ok(())
    }

    async fn disconnect(&self) -> Result<(), DisconnectMountError> {
        self.disconnects.set(self.disconnects.get() + 1);
        if self.fail_disconnect.get() {
            return Err(DisconnectMountError {
                path: PathBuf::from("/test"),
                message: "failed".to_owned(),
            });
        }
        if let Some(stopped) = self.stopped.borrow_mut().take() {
            let _ = stopped.send(());
        }
        Ok(())
    }

    async fn unregister(&self) -> Result<(), UnregisterMountError> {
        self.unregisters.set(self.unregisters.get() + 1);
        if let Some(total) = &self.total_unregisters {
            total.fetch_add(1, Ordering::SeqCst);
        }
        if self.fail_unregister.get() {
            return Err(UnregisterMountError {
                path: PathBuf::from("/test"),
                message: "failed".to_owned(),
            });
        }
        Ok(())
    }
}

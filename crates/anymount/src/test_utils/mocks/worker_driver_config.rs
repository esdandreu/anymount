use std::{cell::RefCell, path::Path};

use crate::{
    domain::{
        ConfigMetadata, ConnectMountError, DisconnectMountError, Driver, Mount,
        MountError, UnregisterMountError,
    },
    drivers::{DriverConfig, OpenConnector, native_storage::NativeStorage},
};

#[derive(serde::Serialize, serde::Deserialize)]
pub struct WorkerDriverConfig;

#[typetag::serde(name = "test-worker")]
impl DriverConfig for WorkerDriverConfig {
    fn init(&self) -> Box<dyn Driver<OpenConnector>> {
        Box::new(ConfiguredTestDriver)
    }
}

struct ConfiguredTestDriver;

#[async_trait::async_trait(?Send)]
impl Driver<OpenConnector> for ConfiguredTestDriver {
    async fn mount(
        &self,
        _: &ConfigMetadata,
        open: OpenConnector,
    ) -> Result<Box<dyn Mount>, MountError> {
        let worker = NativeStorage::open(open)?;
        Ok(Box::new(ConfiguredTestMount(RefCell::new(Some(worker)))))
    }

    async fn unmount(&self, _: &str) -> Result<(), MountError> {
        Ok(())
    }
}

struct ConfiguredTestMount(RefCell<Option<NativeStorage>>);

#[async_trait::async_trait(?Send)]
impl Mount for ConfiguredTestMount {
    fn name(&self) -> &str {
        "no-op"
    }
    fn root(&self) -> &Path {
        Path::new("/tmp/no-op")
    }
    fn is_connected(&self) -> bool {
        self.0.borrow().is_some()
    }
    async fn connect(&self) -> Result<(), ConnectMountError> {
        if self.is_connected() {
            Ok(())
        } else {
            Err(ConnectMountError {
                path: self.root().to_path_buf(),
                message: "worker closed".into(),
            })
        }
    }
    async fn disconnect(&self) -> Result<(), DisconnectMountError> {
        self.0.borrow_mut().take();
        Ok(())
    }
    async fn unregister(&self) -> Result<(), UnregisterMountError> {
        self.0.borrow_mut().take();
        Ok(())
    }
}

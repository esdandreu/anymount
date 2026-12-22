use std::sync::mpsc::{Receiver, Sender};

use crate::{
    LoadedConfig,
    domain::{ConnectStorageError, Storage, StorageConnector},
};

pub struct GatedDropConnector {
    pub record: LoadedConfig,
    pub entered: Sender<()>,
    pub release: Receiver<()>,
}

#[async_trait::async_trait(?Send)]
impl StorageConnector for GatedDropConnector {
    async fn connect(&self) -> Result<Box<dyn Storage>, ConnectStorageError> {
        Err(ConnectStorageError::NotAuthenticated { kind: "test" })
    }
}

impl Drop for GatedDropConnector {
    fn drop(&mut self) {
        let _ = self.entered.send(());
        let _ = self.release.recv();
    }
}

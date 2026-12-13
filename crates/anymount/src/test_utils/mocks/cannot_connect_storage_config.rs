use crate::{
    domain::{ConnectStorageError, Storage, StorageConfig, StorageConnector},
    storages::StorageProvider,
};
use std::rc::Rc;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CannotConnectStorageConfig {
    error_message: String,
}

#[typetag::serde(name = "cannot-connect")]
impl StorageConfig for CannotConnectStorageConfig {}

inventory::submit! {
    crate::storages::StorageAdapter::new::<CannotConnectStorageConfig>()
}

impl StorageProvider for CannotConnectStorageConfig {
    fn create_connector(&self, _identity: String) -> Rc<dyn StorageConnector> {
        Rc::new(self.clone())
    }
}

#[async_trait::async_trait(?Send)]
impl StorageConnector for CannotConnectStorageConfig {
    async fn connect(&self) -> Result<Box<dyn Storage>, ConnectStorageError> {
        Err(ConnectStorageError::Failed {
            kind: self.kind(),
            message: self.error_message.clone(),
        })
    }
}

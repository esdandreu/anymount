use crate::domain::{
    ConnectStorageError, Storage, StorageConfig, StorageConnector,
};
use crate::register_storage_kind;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CannotConnectStorageConfig {
    error_message: String,
}

register_storage_kind!(CannotConnectStorageConfig, "cannot-connect", None);

impl StorageConfig for CannotConnectStorageConfig {
    fn kind(&self) -> &'static str {
        Self::REGISTRATION.kind()
    }

    fn create_connector(&self, _identity: String) -> Box<dyn StorageConnector> {
        Box::new(self.clone())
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

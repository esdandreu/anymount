use crate::domain::{
    ConnectStorageError, Storage, StorageConfig, StorageConnector,
    StorageRegistration,
};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CannotConnectStorageConfig {
    error_message: String,
}

impl CannotConnectStorageConfig {
    const REGISTRATION: StorageRegistration =
        StorageRegistration::new::<Self>("cannot-connect", None);
}

inventory::submit! { CannotConnectStorageConfig::REGISTRATION }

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

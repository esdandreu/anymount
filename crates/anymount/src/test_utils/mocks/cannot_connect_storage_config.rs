use crate::domain::{
    ConnectStorageError, ConnectorContext, Storage, StorageConfig,
    StorageConnector, StorageKind,
};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CannotConnectStorageConfig {
    error_message: String,
}

impl CannotConnectStorageConfig {
    const KIND: StorageKind = StorageKind::new::<Self>("cannot-connect", None);
}

inventory::submit! { CannotConnectStorageConfig::KIND }

impl StorageConfig for CannotConnectStorageConfig {
    fn kind(&self) -> &'static str {
        Self::KIND.kind()
    }

    fn create_connector(
        &self,
        _identity: String,
        _context: &ConnectorContext,
    ) -> Result<Box<dyn StorageConnector>, ConnectStorageError> {
        Ok(Box::new(self.clone()))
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

use super::NoOpStorage;
use crate::domain::{
    ConnectStorageError, ConnectorContext, Storage, StorageConfig,
    StorageConnector, StorageKind,
};

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct EmptyStorageConfig;

impl EmptyStorageConfig {
    const KIND: StorageKind = StorageKind::new::<Self>("empty", Some(&[]));
}

inventory::submit! { EmptyStorageConfig::KIND }

impl StorageConfig for EmptyStorageConfig {
    fn kind(&self) -> &'static str {
        Self::KIND.kind()
    }

    fn create_connector(
        &self,
        _identity: String,
        _context: &ConnectorContext,
    ) -> Result<Box<dyn StorageConnector>, ConnectStorageError> {
        Ok(Box::new(*self))
    }
}

#[async_trait::async_trait(?Send)]
impl StorageConnector for EmptyStorageConfig {
    async fn connect(&self) -> Result<Box<dyn Storage>, ConnectStorageError> {
        Ok(Box::new(NoOpStorage))
    }
}

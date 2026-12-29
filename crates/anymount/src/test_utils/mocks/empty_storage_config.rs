use super::NoOpStorage;
use crate::domain::{
    ConnectStorageError, Storage, StorageConfig, StorageConnector,
};
use crate::register_storage_kind;

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct EmptyStorageConfig;

register_storage_kind!(EmptyStorageConfig, "empty", Some(&[]));

impl StorageConfig for EmptyStorageConfig {
    fn kind(&self) -> &'static str {
        Self::REGISTRATION.kind()
    }

    fn create_connector(&self, _identity: String) -> Box<dyn StorageConnector> {
        Box::new(*self)
    }
}

#[async_trait::async_trait(?Send)]
impl StorageConnector for EmptyStorageConfig {
    async fn connect(&self) -> Result<Box<dyn Storage>, ConnectStorageError> {
        Ok(Box::new(NoOpStorage))
    }
}

use crate::drivers::ConfiguredConnector;
use crate::{
    config::StorageConfig,
    domain::{ConnectStorageError, Storage, StorageConnector},
};
use std::sync::Arc;

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct EmptyStorageConfig;

#[typetag::serde(name = "empty")]
impl StorageConfig for EmptyStorageConfig {
    fn create_connector(&self, _identity: String) -> ConfiguredConnector {
        Arc::new(*self)
    }
}

#[async_trait::async_trait(?Send)]
impl StorageConnector for EmptyStorageConfig {
    async fn connect(&self) -> Result<Box<dyn Storage>, ConnectStorageError> {
        Ok(Box::new(super::NoOpStorage))
    }
}

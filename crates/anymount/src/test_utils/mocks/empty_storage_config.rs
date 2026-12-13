use crate::drivers::OwnershipGuard;
use crate::{
    domain::{
        AuthorizationError, ConnectStorageError, Storage, StorageConfig,
        StorageConnector,
    },
    storages::StorageProvider,
};

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct EmptyStorageConfig;

#[typetag::serde(name = "empty")]
impl StorageConfig for EmptyStorageConfig {}

inventory::submit! {
    crate::storages::StorageAdapter::new::<EmptyStorageConfig>()
}

impl StorageProvider for EmptyStorageConfig {
    fn create_connector(
        &self,
        _identity: String,
        _ownership: Option<OwnershipGuard>,
    ) -> Result<std::rc::Rc<dyn StorageConnector>, AuthorizationError> {
        Ok(std::rc::Rc::new(*self))
    }
}

#[async_trait::async_trait(?Send)]
impl StorageConnector for EmptyStorageConfig {
    async fn connect(&self) -> Result<Box<dyn Storage>, ConnectStorageError> {
        Ok(Box::new(super::NoOpStorage))
    }
}

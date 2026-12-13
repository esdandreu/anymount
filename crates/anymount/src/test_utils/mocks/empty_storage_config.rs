use crate::{
    config::StorageConfig,
    domain::{ConnectStorageError, Storage, StorageConnector},
};
use std::rc::Rc;

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct EmptyStorageConfig;

#[typetag::serde(name = "empty")]
impl StorageConfig for EmptyStorageConfig {
    fn create_connector(&self, _identity: String) -> Rc<dyn StorageConnector> {
        Rc::new(*self)
    }
}

#[async_trait::async_trait(?Send)]
impl StorageConnector for EmptyStorageConfig {
    async fn connect(&self) -> Result<Box<dyn Storage>, ConnectStorageError> {
        Ok(Box::new(super::NoOpStorage))
    }
}

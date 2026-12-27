use super::NoOpStorage;
use crate::domain::{
    ConnectStorageError, Storage, StorageConfig, StorageConnector,
    StorageField, StorageRegistration,
};

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct EmptyStorageConfig;

inventory::submit! { StorageRegistration::new::<EmptyStorageConfig>() }

impl StorageConfig for EmptyStorageConfig {
    fn kind() -> &'static str {
        "empty"
    }

    fn fields() -> Option<&'static [StorageField]> {
        Some(&[])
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

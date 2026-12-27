use super::connect_local;
use crate::domain::{ConnectStorageError, Storage, StorageConnector};

pub struct LocalStorageConnector {
    pub path: String,
}

#[async_trait::async_trait(?Send)]
impl StorageConnector for LocalStorageConnector {
    async fn connect(&self) -> Result<Box<dyn Storage>, ConnectStorageError> {
        connect_local(&self.path).await
    }
}

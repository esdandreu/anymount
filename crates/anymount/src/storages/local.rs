mod local_storage;

pub use local_storage::LocalStorage;
use local_storage::LocalStorageConnector;

use crate::domain::{StorageConfig, StorageConnector};
use serde::{Deserialize, Serialize};

#[derive(Clone, Deserialize, Serialize)]
struct LocalStorageConfig {
    path: String,
}

#[typetag::serde(name = "local")]
impl StorageConfig for LocalStorageConfig {
    fn create_connector(&self, _identity: String) -> Box<dyn StorageConnector> {
        Box::new(LocalStorageConnector {
            path: self.path.clone(),
        })
    }

    fn kind(&self) -> &'static str {
        "local"
    }
}

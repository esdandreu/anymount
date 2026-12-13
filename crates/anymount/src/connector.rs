use std::sync::Arc;

use crate::domain::StorageConnector;

/// The connector handle passed to the selected host's mount driver.
#[cfg(not(target_arch = "wasm32"))]
pub type ConfiguredConnector = Arc<dyn StorageConnector + Send + Sync>;

/// The connector handle passed to the selected host's mount driver.
#[cfg(target_arch = "wasm32")]
pub type ConfiguredConnector = Arc<dyn StorageConnector>;

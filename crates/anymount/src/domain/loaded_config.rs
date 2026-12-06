use std::{fmt, sync::Arc};

use super::{Config, StorageConnector};

/// A saved configuration paired with its live storage connector.
///
/// ```compile_fail
/// use anymount::{Config, LoadedConfig};
///
/// fn replace(record: &mut LoadedConfig, config: Config) {
///     record.config = config;
/// }
/// ```
///
/// ```compile_fail
/// use anymount::{LoadedConfig, domain::StorageConnector};
/// use std::sync::Arc;
///
/// fn replace(record: &mut LoadedConfig, connector: Arc<dyn StorageConnector>) {
///     record.connector = connector;
/// }
/// ```
pub struct LoadedConfig {
    config: Config,
    connector: Arc<dyn StorageConnector>,
}

impl fmt::Debug for LoadedConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoadedConfig").finish_non_exhaustive()
    }
}

impl LoadedConfig {
    /// Creates a connector without modifying the saved configuration.
    pub fn new(config: Config) -> Self {
        let connector = config
            .mount
            .storage
            .create_connector(config.mount.name.clone());
        Self { config, connector }
    }

    /// Returns the saved configuration.
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Returns the connector paired with the saved configuration.
    pub fn connector(&self) -> &Arc<dyn StorageConnector> {
        &self.connector
    }
}

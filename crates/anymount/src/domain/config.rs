use std::{fmt, path::PathBuf, sync::Arc};

use super::{DriverConfig, StorageConfig, StorageConnector};

pub struct Config {
    pub mount: MountConfig,
    pub driver: Option<Box<dyn DriverConfig>>,
}

pub struct MountConfig {
    pub name: String,
    pub path: PathBuf,
    pub storage: Box<dyn StorageConfig>,
}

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

pub trait ConfigRepository {
    type Iter<'a>: Iterator<Item = LoadedConfig>
    where
        Self: 'a;

    fn list(&self) -> Self::Iter<'_>;

    /// Finds a mount configuration by name in this repository.
    fn find(&self, name: &str) -> Result<LoadedConfig, ConfigLookupError> {
        let mut matches = self
            .list()
            .filter(|record| record.config.mount.name == name);
        let record = matches.next();
        if matches.next().is_some() {
            return Err(ConfigLookupError {
                name: name.to_owned(),
            });
        }
        record.ok_or_else(|| ConfigLookupError {
            name: name.to_owned(),
        })
    }
}

#[derive(Debug, thiserror::Error)]
#[error("configuration '{name}' was not found or is ambiguous")]
pub struct ConfigLookupError {
    pub name: String,
}

#[cfg(test)]
mod tests {
    use super::ConfigRepository;
    use crate::test_utils::mocks::TestConfigRepository;

    #[test]
    fn find_rejects_multiple_valid_records_with_the_same_name() {
        let repository =
            TestConfigRepository(vec![("demo", "/first"), ("demo", "/second")]);
        assert!(repository.find("demo").is_err());
        assert!(repository.find("missing").is_err());

        let repository = TestConfigRepository(vec![("demo", "/first")]);
        assert_eq!(
            repository.find("demo").unwrap().config().mount.path,
            std::path::Path::new("/first")
        );
    }
}

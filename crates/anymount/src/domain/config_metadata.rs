use std::path::PathBuf;

use super::Config;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigMetadata {
    pub name: String,
    pub path: PathBuf,
    pub storage_type: String,
}

impl From<&Config> for ConfigMetadata {
    fn from(config: &Config) -> Self {
        Self {
            name: config.mount.name.clone(),
            path: config.mount.path.clone(),
            storage_type: config.mount.storage.kind().to_owned(),
        }
    }
}

impl From<Config> for ConfigMetadata {
    fn from(config: Config) -> Self {
        Self {
            name: config.mount.name,
            path: config.mount.path,
            storage_type: config.mount.storage.kind().to_owned(),
        }
    }
}

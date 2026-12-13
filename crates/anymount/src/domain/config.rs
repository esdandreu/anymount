use std::{any::Any, path::PathBuf};

use super::{AuthorizationError, ConfigMetadata};

pub struct Config {
    pub mount: MountConfig,
    pub driver: Option<Box<dyn DriverConfig>>,
}

pub struct MountConfig {
    pub name: String,
    pub path: PathBuf,
    pub storage: Box<dyn StorageConfig>,
}

#[typetag::serde(tag = "type")]
pub trait StorageConfig: dyn_clone::DynClone + Send + Sync + Any {
    fn kind(&self) -> &'static str {
        std::any::type_name::<Self>()
    }

    fn validate(&self) -> Result<(), AuthorizationError> {
        Ok(())
    }
}

dyn_clone::clone_trait_object!(StorageConfig);

#[typetag::serde(tag = "type")]
pub trait DriverConfig: Send + Sync + Any {
    fn kind(&self) -> &'static str {
        std::any::type_name::<Self>()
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

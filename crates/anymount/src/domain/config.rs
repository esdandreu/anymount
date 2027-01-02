use super::{AccessMode, DriverConfig, StorageConfig};
use std::path::PathBuf;

pub struct Config {
    pub mount: MountConfig,
    pub driver: Option<Box<dyn DriverConfig>>,
}

pub struct MountConfig {
    pub name: String,
    pub path: PathBuf,
    /// Access requested by the mount.
    pub access_mode: AccessMode,
    pub storage: Box<dyn StorageConfig>,
}

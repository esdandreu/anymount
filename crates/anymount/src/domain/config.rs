use super::{DriverConfig, StorageConfig};
use std::path::PathBuf;

pub struct Config {
    pub mount: MountConfig,
    pub driver: Option<Box<dyn DriverConfig>>,
}

pub struct MountConfig {
    pub name: String,
    pub path: PathBuf,
    /// Restricts the mount to read access.
    pub read_only: bool,
    pub storage: Box<dyn StorageConfig>,
}

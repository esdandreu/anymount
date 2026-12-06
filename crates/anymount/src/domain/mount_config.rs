use std::path::PathBuf;

use super::StorageConfig;

pub struct MountConfig {
    pub name: String,
    pub path: PathBuf,
    pub storage: Box<dyn StorageConfig>,
}

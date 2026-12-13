use crate::drivers::ConfiguredConnector;
use crate::drivers::fuse::fuse_mount::FuseMount;
use crate::drivers::fuse::{NoCacheFsCache, StorageFilesystem};
use crate::{
    domain::{ConfigMetadata, Driver, Mount, MountError},
    drivers::DriverConfig,
};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize)]
pub struct FuseDriverConfig;

#[typetag::serde(name = "fuse")]
impl DriverConfig for FuseDriverConfig {
    fn init(&self) -> Box<dyn Driver<ConfiguredConnector>> {
        Box::new(FuseDriver)
    }
}

inventory::submit! {
    crate::drivers::DefaultDriverConfig {
        priority: 0,
        config: &FuseDriverConfig,
    }
}

#[derive(Default)]
pub struct FuseDriver;

#[async_trait(?Send)]
impl Driver<ConfiguredConnector> for FuseDriver {
    async fn mount(
        &self,
        config: &ConfigMetadata,
        connector: ConfiguredConnector,
    ) -> Result<Box<dyn Mount>, MountError> {
        let name = &config.name;
        let path = &config.path;
        let storage = tokio::task::spawn_blocking(move || {
            super::native_storage::NativeStorage::open(connector)
        })
        .await
        .map_err(|source| MountError::CannotMountAtPath {
            path: path.to_path_buf(),
            message: source.to_string(),
        })??;
        std::fs::create_dir_all(path).map_err(|source| {
            MountError::CannotMountAtPath {
                path: path.to_path_buf(),
                message: source.to_string(),
            }
        })?;
        let path = path.canonicalize().map_err(|source| {
            MountError::CannotMountAtPath {
                path: path.to_path_buf(),
                message: source.to_string(),
            }
        })?;
        let filesystem = StorageFilesystem::new_with_cache(
            storage,
            Arc::new(NoCacheFsCache::new()),
        );
        let mut config = fuser::Config::default();
        config
            .mount_options
            .push(fuser::MountOption::FSName(format!("anymount:{name}")));
        let session = fuser::spawn_mount(filesystem, &path, &config).map_err(
            |source| MountError::CannotMountAtPath {
                path: path.clone(),
                message: source.to_string(),
            },
        )?;
        Ok(Box::new(FuseMount::new(name.to_owned(), path, session)))
    }

    async fn unmount(&self, _name: &str) -> Result<(), MountError> {
        Ok(())
    }
}

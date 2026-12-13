use crate::domain::OpenConnector;
use crate::drivers::fuse::fuse_mount::FuseMount;
use crate::drivers::fuse::{NoCacheFsCache, StorageFilesystem};
use crate::{
    domain::{ConfigMetadata, Driver, DriverConfig, Mount, MountError},
    drivers::DriverAdapter,
};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize)]
pub struct FuseDriverConfig;

#[typetag::serde(name = "fuse")]
impl DriverConfig for FuseDriverConfig {}

impl From<&FuseDriverConfig> for FuseDriver {
    fn from(_: &FuseDriverConfig) -> Self {
        Self
    }
}

inventory::submit! { DriverAdapter::new::<FuseDriverConfig, FuseDriver>() }

inventory::submit! {
    crate::drivers::DefaultDriverConfig {
        priority: 0,
        config: &FuseDriverConfig,
    }
}

/// Creates FUSE mounts.
pub struct FuseDriver;

#[async_trait(?Send)]
impl Driver for FuseDriver {
    async fn mount(
        &self,
        config: &ConfigMetadata,
        open: OpenConnector,
    ) -> Result<Box<dyn Mount>, MountError> {
        let name = &config.name;
        let path = &config.path;
        let storage = tokio::task::spawn_blocking(move || {
            super::native_storage::NativeStorage::open(open)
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

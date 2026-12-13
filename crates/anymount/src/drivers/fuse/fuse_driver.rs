use crate::drivers::fuse::fuse_mount::FuseMount;
use crate::drivers::fuse::{NoCacheFsCache, StorageFilesystem};
use crate::{
    domain::{ConfigMetadata, Driver, DriverConfig, Mount, MountError},
    drivers::{DriverAdapter, DriverProvider, OpenConnector},
};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::{cell::Cell, sync::Arc};

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize)]
pub struct FuseDriverConfig;

#[typetag::serde(name = "fuse")]
impl DriverConfig for FuseDriverConfig {}

impl DriverProvider for FuseDriverConfig {
    fn init(&self, open: OpenConnector) -> Box<dyn Driver> {
        Box::new(FuseDriver {
            open: Cell::new(Some(open)),
        })
    }
}

inventory::submit! { DriverAdapter::new::<FuseDriverConfig>() }

inventory::submit! {
    crate::drivers::DefaultDriverConfig {
        priority: 0,
        config: &FuseDriverConfig,
    }
}

/// Creates FUSE mounts.
pub struct FuseDriver {
    open: Cell<Option<OpenConnector>>,
}

#[async_trait(?Send)]
impl Driver for FuseDriver {
    async fn mount(
        &self,
        config: &ConfigMetadata,
    ) -> Result<Box<dyn Mount>, MountError> {
        let name = &config.name;
        let path = &config.path;
        let open =
            self.open
                .take()
                .ok_or_else(|| MountError::CannotMountAtPath {
                    path: path.to_path_buf(),
                    message: "driver has already been used to mount".into(),
                })?;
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

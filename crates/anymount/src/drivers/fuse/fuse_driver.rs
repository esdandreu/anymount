use crate::domain::{
    ConnectorObservation, Driver, DriverConfig, Mount, MountConfig, MountError,
};
use crate::drivers::adapters::blocking_storage::BlockingStorage;
use crate::drivers::fuse::fuse_mount::FuseMount;
use crate::drivers::fuse::{NoCacheFsCache, StorageFilesystem};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize)]
pub struct FuseDriverConfig;

#[typetag::serde(name = "fuse")]
impl DriverConfig for FuseDriverConfig {
    fn init(&self) -> Box<dyn Driver> {
        Box::new(FuseDriver)
    }
}

inventory::submit! {
    crate::domain::DefaultDriverConfig {
        priority: 0,
        config: &FuseDriverConfig,
    }
}

/// Creates FUSE mounts.
#[derive(Default)]
pub struct FuseDriver;

#[async_trait(?Send)]
impl Driver for FuseDriver {
    async fn mount(
        &self,
        mount: &MountConfig,
    ) -> Result<Box<dyn Mount>, MountError> {
        mount_storage(mount, None).await
    }

    async fn mount_with_observer(
        &self,
        mount: &MountConfig,
        observer: ConnectorObservation,
    ) -> Result<Box<dyn Mount>, MountError> {
        mount_storage(mount, Some(observer)).await
    }

    async fn unmount(&self, _name: &str) -> Result<(), MountError> {
        Ok(())
    }
}

async fn mount_storage(
    mount: &MountConfig,
    observer: Option<ConnectorObservation>,
) -> Result<Box<dyn Mount>, MountError> {
    let name = &mount.name;
    let path = &mount.path;
    let storage = BlockingStorage::open_mount(mount, observer).await?;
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
    let session =
        fuser::spawn_mount(filesystem, &path, &config).map_err(|source| {
            MountError::CannotMountAtPath {
                path: path.clone(),
                message: source.to_string(),
            }
        })?;
    Ok(Box::new(FuseMount::new(name.to_owned(), path, session)))
}

pub mod config_repositories;
pub mod domain;
pub mod drivers;
pub mod mount;
mod read_dir;
mod read_file_at;
pub mod storages;
#[cfg(test)]
pub mod test_utils;

#[doc(hidden)]
pub use inventory::submit as __submit_storage_kind;
#[doc(hidden)]
pub use typetag as __storage_config_typetag;

pub use domain::{
    Config, ConfigLookupError, ConfigRepository, ConfigUpdate,
    ConfigUpdateError, DirEntry, DirStream, DriverUpdate, MountConfigUpdate,
    ReadDirError, ReadFileAtError, StartWriteFileError, Storage, StoragePath,
    StorageUpdate, WriteFileError, WriteFileSession,
};
pub use mount::{MountError, mount};
pub use read_dir::read_dir;
pub use read_file_at::read_file_at;

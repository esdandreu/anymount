#[cfg(unix)]
mod open_config_file_unix;
#[cfg(windows)]
mod open_config_file_windows;

#[cfg(unix)]
pub use open_config_file_unix::{ConfigFileSecurity, replace_config_file};
#[cfg(windows)]
pub use open_config_file_windows::{ConfigFileSecurity, replace_config_file};

#[cfg(unix)]
use open_config_file_unix::{
    has_single_link, open_config_file as open_platform_config_file,
    owner_mismatch, rename_staged_file,
};
#[cfg(windows)]
use open_config_file_windows::{
    has_single_link, open_config_file as open_platform_config_file,
    owner_mismatch, rename_staged_file,
};

use std::fs::File;
use std::io;
use std::path::Path;

use tempfile::NamedTempFile;

use super::ReadConfigError;
use crate::domain::ConfigUpdateError;

pub fn open_config_file(
    path: &Path,
    owner_directories: &[&Path],
    single_link: bool,
) -> Result<File, ReadConfigError> {
    let file = open_platform_config_file(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(ReadConfigError::NotAConfigFile);
    }
    if single_link && !has_single_link(&file, &metadata)? {
        return Err(ReadConfigError::MultipleLinks);
    }
    if let Some((file_owner, directory_owner)) =
        owner_mismatch(&metadata, owner_directories)?
    {
        return Err(ReadConfigError::OwnerMismatch {
            file_owner,
            directory_owner,
        });
    }
    Ok(file)
}

fn replace_and_sync(
    temporary: NamedTempFile,
    target: &Path,
    sync: impl FnOnce() -> io::Result<()>,
) -> Result<(), ConfigUpdateError> {
    rename_staged_file(temporary, target)
        .map_err(|_| ConfigUpdateError::Failed)?;
    sync().map_err(|_| ConfigUpdateError::DurabilityUnconfirmed)
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use tempfile::TempDir;

    use super::*;

    #[test]
    fn sync_failure_reports_visible_replacement() {
        let directory = TempDir::new().expect("temporary directory");
        let target = directory.path().join("config.toml");
        std::fs::write(&target, b"old").expect("write config");
        let mut temporary =
            NamedTempFile::new_in(directory.path()).expect("stage replacement");
        temporary.write_all(b"new").expect("write replacement");

        let result = replace_and_sync(temporary, &target, || {
            Err(io::Error::other("directory sync failed"))
        });

        assert_eq!(result, Err(ConfigUpdateError::DurabilityUnconfirmed));
        assert_eq!(std::fs::read(&target).expect("read replacement"), b"new");
    }
}

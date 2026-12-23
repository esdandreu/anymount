#[cfg(unix)]
#[path = "open_config_file_unix.rs"]
mod implementation;
#[cfg(windows)]
#[path = "open_config_file_windows.rs"]
mod implementation;

use std::fs::File;
use std::io;
use std::path::Path;

use tempfile::NamedTempFile;

use super::ReadConfigError;
use crate::domain::ConfigUpdateError;

pub use implementation::{
    ConfigFileSecurity, confirm_durability, file_identity, open_lock,
    replace_config_file, validate_lock,
};

pub fn open_config_file(
    path: &Path,
    owner_directories: &[&Path],
    single_link: bool,
) -> Result<File, ReadConfigError> {
    let file = implementation::open_config_file(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(ReadConfigError::NotAConfigFile);
    }
    if single_link && !implementation::has_single_link(&file, &metadata)? {
        return Err(ReadConfigError::MultipleLinks);
    }
    if let Some((file_owner, directory_owner)) =
        implementation::owner_mismatch(&metadata, owner_directories)?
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
    implementation::rename_staged_file(temporary, target)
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

use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use crate::domain::ConfigUpdateError;

use super::replace_and_sync;

pub fn open_config_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
}

pub fn has_single_link(_: &File, metadata: &Metadata) -> io::Result<bool> {
    Ok(metadata.nlink() == 1)
}

pub fn file_identity(file: &File) -> io::Result<(u64, u64)> {
    let metadata = file.metadata()?;
    Ok((metadata.dev(), metadata.ino()))
}

pub fn open_lock(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    validate_lock(&file)?;
    Ok(file)
}

pub fn validate_lock(file: &File) -> io::Result<()> {
    let metadata = file.metadata()?;
    if !metadata.is_file() || !has_single_link(file, &metadata)? {
        return Err(io::Error::other("invalid transaction lock"));
    }
    Ok(())
}

pub fn owner_mismatch(
    metadata: &Metadata,
    owner_directories: &[&Path],
) -> io::Result<Option<(u32, u32)>> {
    let file_owner = metadata.uid();
    for directory in owner_directories {
        let directory_owner = directory.metadata()?.uid();
        if file_owner != directory_owner {
            return Ok(Some((file_owner, directory_owner)));
        }
    }
    Ok(None)
}

pub struct ConfigFileSecurity(File);

impl ConfigFileSecurity {
    pub fn from_open_file(file: File) -> io::Result<Self> {
        Ok(Self(file))
    }

    pub fn create_staging_file(
        self,
        directory: &Path,
    ) -> io::Result<tempfile::NamedTempFile> {
        let source_uid = self.0.metadata()?.uid();
        let temporary = tempfile::NamedTempFile::new_in(directory)?;
        require_matching_owner(
            source_uid,
            temporary.as_file().metadata()?.uid(),
        )?;
        Ok(temporary)
    }
}

fn require_matching_owner(
    source_uid: u32,
    temporary_uid: u32,
) -> io::Result<()> {
    if source_uid != temporary_uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "replacement would change configuration file ownership",
        ));
    }
    Ok(())
}

pub fn replace_config_file(
    temporary: tempfile::NamedTempFile,
    target: &Path,
    directory: &Path,
) -> Result<(), ConfigUpdateError> {
    let parent =
        File::open(directory).map_err(|_| ConfigUpdateError::Failed)?;
    replace_and_sync(temporary, target, || sync_directory(&parent))
}

pub fn confirm_durability(target: &Path, directory: &Path) -> io::Result<()> {
    File::open(target)?.sync_all()?;
    sync_directory(&File::open(directory)?)
}

fn sync_directory(directory: &File) -> io::Result<()> {
    // macOS File::sync_all uses F_FULLFSYNC rather than fsync.
    loop {
        // SAFETY: The borrowed directory owns the descriptor during the call.
        if unsafe { libc::fsync(directory.as_raw_fd()) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

pub fn rename_staged_file(
    temporary: tempfile::NamedTempFile,
    target: &Path,
) -> io::Result<()> {
    temporary
        .persist(target)
        .map(drop)
        .map_err(|error| error.error)
}

#[cfg(test)]
mod tests {
    use std::{io, os::unix::fs::PermissionsExt};

    use tempfile::TempDir;

    use crate::{
        ConfigRepository,
        config_repositories::ConfigDir,
        domain::{CredentialEdit, CredentialUpdate},
    };

    use super::super::super::{ConfigFile, ReadConfigError};
    use super::require_matching_owner;

    #[test]
    fn rejects_fifo_without_blocking() {
        use std::{process::Command, sync::mpsc, time::Duration};

        let dir = TempDir::new().expect("create temp dir");
        let path = dir.path().join("pipe.toml");
        assert!(
            Command::new("mkfifo")
                .arg(&path)
                .status()
                .expect("run mkfifo")
                .success()
        );
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(matches!(
                ConfigFile::read(&path),
                Err(ReadConfigError::NotAConfigFile)
            ));
        });
        assert!(
            receiver
                .recv_timeout(Duration::from_secs(2))
                .expect("FIFO read must not block")
        );
    }

    #[test]
    fn reads_config_with_writable_permissions() {
        let dir = TempDir::new().expect("create temp dir");
        let path = dir.path().join("demo.toml");
        std::fs::write(
            &path,
            r#"
path = "/mnt/test"
[storage]
type = "cannot-connect"
error_message = "writable"
"#,
        )
        .expect("write config");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666))
            .expect("set writable permissions");

        assert!(ConfigDir::new(dir.path().into()).find("demo").is_ok());
    }

    #[test]
    fn rejects_replacement_owned_by_a_different_user() {
        let error = require_matching_owner(1000, 1001)
            .expect_err("replacement would change ownership");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn saved_credentials_have_owner_only_permissions() {
        let directory = TempDir::new().expect("temporary directory");
        let path = directory.path().join("demo.json");
        std::fs::write(
            &path,
            r#"{"path":"/mnt/demo","storage":{"type":"onedrive","root":"/","endpoint":"https://graph.microsoft.com/v1.0"}}"#,
        )
        .expect("write config");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        repository
            .update(
                "demo",
                CredentialUpdate {
                    generation: 1,
                    storage_type: "onedrive",
                    fields: vec![CredentialEdit {
                        path: &["access_token"],
                        value: Some("replacement-access".into()),
                    }],
                }
                .into(),
            )
            .await
            .expect("save credentials");
        assert_eq!(
            std::fs::metadata(path)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
}

use std::fs::{File, OpenOptions};
use std::io::Read;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use crate::domain::DriverConfig;
use crate::domain::{Config, MountConfig, StorageConfig};

use super::config_format::ConfigFormat;

#[derive(Debug)]
pub struct ConfigFile {
    pub entry: PathBuf,
    pub target: PathBuf,
    format: ConfigFormat,
}

impl ConfigFile {
    pub fn resolve(entry: PathBuf) -> Result<Self, (PathBuf, ReadConfigError)> {
        let Some(format) = ConfigFormat::from_path(&entry) else {
            return Err((entry, ReadConfigError::NotAConfigFile));
        };
        let target = match entry.canonicalize() {
            Ok(target) => target,
            Err(error) => return Err((entry, error.into())),
        };
        Ok(Self {
            entry,
            target,
            format,
        })
    }

    pub fn read(&self) -> Result<Config, ReadConfigError> {
        self.load(false)
    }

    pub fn read_for_ownership(&self) -> Result<Config, ReadConfigError> {
        self.load(true)
    }

    fn load(&self, single_link: bool) -> Result<Config, ReadConfigError> {
        let name = self
            .entry
            .file_stem()
            .and_then(|stem| stem.to_str())
            .ok_or(ReadConfigError::NotAConfigFile)?;
        let directory =
            self.entry.parent().ok_or(ReadConfigError::NotAConfigFile)?;
        let mut contents = String::new();
        open_config_file(&self.target, directory, single_link)?
            .read_to_string(&mut contents)?;
        let content: ConfigFileContent = self.format.deserialize(&contents)?;
        Ok(Config {
            mount: MountConfig {
                name: name.to_owned(),
                path: content.path,
                storage: content.storage,
            },
            driver: content.driver,
        })
    }
}

fn open_config_file(
    path: &Path,
    _owner_directory: &Path,
    single_link: bool,
) -> Result<File, ReadConfigError> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NONBLOCK);
    let file = options.open(path)?;

    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(ReadConfigError::NotAConfigFile);
    }

    if single_link && !has_single_link(&file, &metadata)? {
        return Err(ReadConfigError::MultipleLinks);
    }

    #[cfg(unix)]
    {
        let directory_owner = _owner_directory.metadata()?.uid();
        if metadata.uid() != directory_owner {
            return Err(ReadConfigError::OwnerMismatch {
                file_owner: metadata.uid(),
                directory_owner,
            });
        }
    }

    Ok(file)
}

#[cfg(unix)]
fn has_single_link(
    _: &File,
    metadata: &std::fs::Metadata,
) -> std::io::Result<bool> {
    Ok(metadata.nlink() == 1)
}

#[cfg(windows)]
fn has_single_link(
    file: &File,
    _: &std::fs::Metadata,
) -> std::io::Result<bool> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        },
    };

    let mut information = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: The file handle is live and the output points to writable storage.
    unsafe {
        GetFileInformationByHandle(
            HANDLE(file.as_raw_handle()),
            &mut information,
        )
    }
    .map_err(std::io::Error::other)?;
    Ok(information.nNumberOfLinks == 1)
}

#[derive(serde::Deserialize)]
struct ConfigFileContent {
    path: PathBuf,
    storage: Box<dyn StorageConfig>,
    driver: Option<Box<dyn DriverConfig>>,
}

#[derive(Debug, thiserror::Error)]
pub enum ReadConfigError {
    #[error("not a configuration file")]
    NotAConfigFile,

    #[error("configuration is hard linked")]
    MultipleLinks,

    #[error("failed to read file: {source}")]
    CannotReadFile {
        #[from]
        source: std::io::Error,
    },

    #[cfg(unix)]
    #[error(
        "configuration file owner {file_owner} differs from directory owner \
         {directory_owner}"
    )]
    OwnerMismatch {
        file_owner: u32,
        directory_owner: u32,
    },

    #[error("failed to deserialize configuration: invalid configuration")]
    CannotDeserialize,

    #[error(
        "failed to deserialize configuration: invalid configuration at byte {offset}"
    )]
    CannotDeserializeAtOffset { offset: usize },

    #[error(
        "failed to deserialize configuration: invalid configuration at line {line}, column {column}"
    )]
    CannotDeserializeAtLine { line: usize, column: usize },

    #[error("failed to initialize storage connector")]
    CannotInitializeConnector,
}

impl ReadConfigError {
    pub fn warn(&self, path: &Path) {
        if !matches!(self, Self::NotAConfigFile) {
            tracing::warn!(error = %self, path = %path.display(), "failed to read config");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::{config_repositories::ConfigDir, domain::ConfigRepository};
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use tempfile::TempDir;

    #[test]
    fn read_config_not_a_config_file() {
        let dir = TempDir::new().expect("create temp dir");
        let path = dir.path().join("demo.txt");
        std::fs::write(&path, "not a config").expect("write config");

        assert!(matches!(
            ConfigFile::resolve(path),
            Err((_, ReadConfigError::NotAConfigFile))
        ));
    }

    #[test]
    fn read_config_cannot_deserialize() {
        let dir = TempDir::new().expect("create temp dir");
        let path = dir.path().join("demo.toml");
        std::fs::write(
            &path,
            r#"
path = "/mnt/test"
[storage]
type = "unknown"
key = "value"
"#,
        )
        .expect("write config");

        let file = ConfigFile::resolve(path).expect("resolve config");
        assert!(matches!(
            file.read(),
            Err(ReadConfigError::CannotDeserialize
                | ReadConfigError::CannotDeserializeAtOffset { .. })
        ));
    }

    #[cfg(unix)]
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
            let file = ConfigFile::resolve(path).expect("resolve fifo");
            let _ = sender.send(matches!(
                file.read(),
                Err(ReadConfigError::NotAConfigFile)
            ));
        });
        assert!(
            receiver
                .recv_timeout(Duration::from_secs(2))
                .expect("FIFO read must not block")
        );
    }

    #[cfg(unix)]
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

    #[cfg(unix)]
    #[test]
    fn reads_symlinked_config() {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new().expect("create temp dir");
        let target = dir.path().join("target.toml");
        let link = dir.path().join("demo.toml");
        std::fs::write(
            &target,
            r#"
path = "/mnt/test"
[storage]
type = "cannot-connect"
error_message = "symlink"
"#,
        )
        .expect("write config");
        symlink(&target, &link).expect("create symlink");

        assert!(ConfigDir::new(dir.path().into()).find("demo").is_ok());
    }

    #[test]
    fn parse_errors_do_not_expose_configuration_secrets() {
        let directory = TempDir::new().expect("temporary directory");
        let path = directory.path().join("drive.toml");
        std::fs::write(&path, "access_token = sentinel-secret")
            .expect("write invalid configuration");
        let file = ConfigFile::resolve(path).expect("resolve config");
        let error = file.read().err().expect("parse failure");
        assert!(matches!(
            error,
            ReadConfigError::CannotDeserializeAtOffset { .. }
        ));
        assert!(!format!("{error:?} {error}").contains("sentinel-secret"));
    }
}

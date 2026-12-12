mod patch;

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
        self.load(false).map(|(config, _)| config)
    }

    pub fn read_for_ownership(
        &self,
    ) -> Result<(Config, String), ReadConfigError> {
        self.load(true)
    }

    fn load(
        &self,
        single_link: bool,
    ) -> Result<(Config, String), ReadConfigError> {
        let name = self
            .entry
            .file_stem()
            .and_then(|stem| stem.to_str())
            .ok_or(ReadConfigError::NotAConfigFile)?;
        let directory =
            self.entry.parent().ok_or(ReadConfigError::NotAConfigFile)?;
        let contents = self.contents(&[directory], single_link)?;
        let content: ConfigFileContent = self.format.deserialize(&contents)?;
        Ok((
            Config {
                mount: MountConfig {
                    name: name.to_owned(),
                    path: content.path,
                    storage: content.storage,
                },
                driver: content.driver,
            },
            contents,
        ))
    }

    fn contents(
        &self,
        owners: &[&Path],
        single_link: bool,
    ) -> Result<String, ReadConfigError> {
        let mut contents = String::new();
        open_config_file(&self.target, owners, single_link)?
            .read_to_string(&mut contents)?;
        Ok(contents)
    }
}

fn open_config_file(
    path: &Path,
    _owner_directories: &[&Path],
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
    for directory in _owner_directories {
        let directory_owner = directory.metadata()?.uid();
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
    use crate::{
        config_repositories::ConfigDir,
        domain::{ConfigRepository, CredentialEdit, CredentialUpdate},
    };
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
    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn saves_symlinked_toml_with_extensionless_target() {
        let directory = TempDir::new().expect("temporary directory");
        let target = directory.path().join("credentials");
        let link = directory.path().join("drive.toml");
        std::fs::write(
            &target,
            "path = '/mnt/demo'\n[storage]\ntype = 'onedrive'\nroot = '/'\nendpoint = 'https://graph.microsoft.com/v1.0'\naccess_token = 'old'\n",
        )
        .expect("write config");
        std::os::unix::fs::symlink(&target, &link).expect("create symlink");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        let record = repository.find("drive").expect("load record");
        repository
            .save_update(
                record.record_id().map(AsRef::as_ref).expect("record ID"),
                CredentialUpdate {
                    generation: 1,
                    storage_type: "onedrive",
                    fields: vec![
                        CredentialEdit {
                            path: &["access_token"],
                            value: Some("replacement-access".into()),
                        },
                        CredentialEdit {
                            path: &["refresh_token"],
                            value: Some("replacement-refresh".into()),
                        },
                    ],
                },
            )
            .await
            .expect("save credentials");

        assert!(
            std::fs::symlink_metadata(&link)
                .expect("link metadata")
                .file_type()
                .is_symlink()
        );
        let actual: toml::Value = toml::from_str(
            &std::fs::read_to_string(&target).expect("read target"),
        )
        .expect("toml format retained");
        assert_eq!(
            actual["storage"]["refresh_token"].as_str(),
            Some("replacement-refresh")
        );
        assert!(repository.find("drive").is_err());

        let other = directory.path().join("other-credentials");
        let original = "path = '/mnt/other'\n[storage]\ntype = 'onedrive'\nroot = '/'\nendpoint = 'https://graph.microsoft.com/v1.0'\n";
        std::fs::write(&other, original).expect("write other record");
        std::fs::remove_file(&link).expect("remove link");
        std::os::unix::fs::symlink(&other, &link).expect("retarget link");
        let update = CredentialUpdate {
            generation: 2,
            storage_type: "onedrive",
            fields: vec![CredentialEdit {
                path: &["refresh_token"],
                value: None,
            }],
        };
        assert!(
            repository
                .save_update(
                    record.record_id().map(AsRef::as_ref).expect("record ID"),
                    update
                )
                .await
                .is_err()
        );
        assert_eq!(
            std::fs::read_to_string(other).expect("read other"),
            original
        );
        let retained: toml::Value = toml::from_str(
            &std::fs::read_to_string(target).expect("read original target"),
        )
        .expect("toml");
        assert_eq!(
            retained["storage"]["refresh_token"].as_str(),
            Some("replacement-refresh")
        );
        assert!(repository.find("drive").is_ok());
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
    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn saved_credentials_have_owner_only_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let directory = TempDir::new().expect("temporary directory");
        let path = directory.path().join("demo.json");
        std::fs::write(
            &path,
            r#"{"path":"/mnt/demo","storage":{"type":"onedrive","root":"/","endpoint":"https://graph.microsoft.com/v1.0"}}"#,
        )
        .expect("write config");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        let record = repository.find("demo").expect("load record");
        repository
            .save_update(
                record.record_id().map(AsRef::as_ref).expect("record ID"),
                CredentialUpdate {
                    generation: 1,
                    storage_type: "onedrive",
                    fields: vec![CredentialEdit {
                        path: &["access_token"],
                        value: Some("replacement-access".into()),
                    }],
                },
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

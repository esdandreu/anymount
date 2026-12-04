use std::fs::{File, OpenOptions};
use std::io::Read;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use crate::domain::DriverConfig;
use crate::domain::{Config, MountConfig, StorageConfig};

pub fn read_config(path: &Path) -> Result<Config, ReadConfigError> {
    let name = path
        .file_stem()
        .and_then(|file_stem| file_stem.to_str())
        .ok_or(ReadConfigError::NotAConfigFile)?
        .to_owned();
    let content = read_config_file(path)?;
    Ok(Config {
        mount: MountConfig {
            name,
            path: content.path,
            storage: content.storage,
        },
        driver: content.driver,
    })
}

fn read_config_file(path: &Path) -> Result<ConfigFileContent, ReadConfigError> {
    let format =
        ConfigFormat::from_path(path).ok_or(ReadConfigError::NotAConfigFile)?;
    let mut file = open_config_file(path)?;
    let mut contents = String::new();
    file.read_to_string(&mut contents)
        .map_err(|source| ReadConfigError::CannotReadFile { source })?;
    format.deserialize(&contents)
}

fn open_config_file(path: &Path) -> Result<File, ReadConfigError> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NONBLOCK);
    let file = options
        .open(path)
        .map_err(|source| ReadConfigError::CannotReadFile { source })?;

    let metadata = file
        .metadata()
        .map_err(|source| ReadConfigError::CannotReadFile { source })?;
    if !metadata.is_file() {
        return Err(ReadConfigError::NotAConfigFile);
    }

    #[cfg(unix)]
    {
        let directory_metadata = path
            .parent()
            .ok_or(ReadConfigError::NotAConfigFile)?
            .metadata()
            .map_err(|source| ReadConfigError::CannotReadFile { source })?;
        if metadata.uid() != directory_metadata.uid() {
            return Err(ReadConfigError::OwnerMismatch {
                file_owner: metadata.uid(),
                directory_owner: directory_metadata.uid(),
            });
        }
    }

    Ok(file)
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ConfigFileContent {
    path: PathBuf,
    storage: Box<dyn StorageConfig>,
    driver: Option<Box<dyn DriverConfig>>,
}

pub enum ConfigFormat {
    Toml,
    Json,
    Yaml,
}

impl ConfigFormat {
    pub fn from_path(path: &Path) -> Option<Self> {
        match path.extension()?.to_str()? {
            "toml" => Some(Self::Toml),
            "json" => Some(Self::Json),
            "yaml" | "yml" => Some(Self::Yaml),
            _ => None,
        }
    }

    fn deserialize(
        &self,
        contents: &str,
    ) -> Result<ConfigFileContent, ReadConfigError> {
        match self {
            Self::Toml => {
                toml::from_str(contents).map_err(|error: toml::de::Error| {
                    error.span().map_or(
                        ReadConfigError::CannotDeserialize,
                        |span| ReadConfigError::CannotDeserializeAtOffset {
                            offset: span.start,
                        },
                    )
                })
            }
            Self::Json => serde_json::from_str(contents).map_err(
                |error: serde_json::Error| {
                    if error.line() == 0 {
                        ReadConfigError::CannotDeserialize
                    } else {
                        ReadConfigError::CannotDeserializeAtLine {
                            line: error.line(),
                            column: error.column(),
                        }
                    }
                },
            ),
            Self::Yaml => serde_yaml::from_str(contents).map_err(
                |error: serde_yaml::Error| {
                    error.location().map_or(
                        ReadConfigError::CannotDeserialize,
                        |location| ReadConfigError::CannotDeserializeAtLine {
                            line: location.line(),
                            column: location.column(),
                        },
                    )
                },
            ),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ReadConfigError {
    #[error("not a configuration file")]
    NotAConfigFile,

    #[error("failed to read file: {source}")]
    CannotReadFile { source: std::io::Error },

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
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use tempfile::TempDir;

    #[test]
    fn read_config_not_a_config_file() {
        let dir = TempDir::new().expect("create temp dir");
        let path = dir.path().join("demo.txt");
        std::fs::write(&path, "not a config").expect("write config");

        assert!(matches!(
            read_config_file(&path),
            Err(ReadConfigError::NotAConfigFile)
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

        assert!(matches!(
            read_config_file(&path),
            Err(ReadConfigError::CannotDeserialize
                | ReadConfigError::CannotDeserializeAtOffset { .. })
        ));
    }

    #[test]
    fn parse_errors_do_not_expose_configuration_secrets() {
        let directory = TempDir::new().expect("temporary directory");
        let path = directory.path().join("drive.toml");
        std::fs::write(&path, "access_token = sentinel-secret")
            .expect("write invalid configuration");
        let error = read_config(&path).err().expect("invalid configuration");
        assert!(matches!(
            error,
            ReadConfigError::CannotDeserializeAtOffset { .. }
        ));
        assert!(!format!("{error:?} {error}").contains("sentinel-secret"));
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
            let _ = sender.send(matches!(
                read_config_file(&path),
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

        assert!(read_config_file(&path).is_ok());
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

        assert!(read_config_file(&link).is_ok());
    }
}

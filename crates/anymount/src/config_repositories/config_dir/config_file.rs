mod open_config_file;
mod patch;

use std::io::Read;
use std::path::{Path, PathBuf};

use crate::domain::{
    AccessMode, Config, DriverConfig, MountConfig, StorageConfig,
};

use super::config_format::ConfigFormat;
use open_config_file::open_config_file;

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

    pub fn read(entry: &Path) -> Result<Config, ReadConfigError> {
        let format = ConfigFormat::from_path(entry)
            .ok_or(ReadConfigError::NotAConfigFile)?;
        let name = entry
            .file_stem()
            .and_then(|stem| stem.to_str())
            .ok_or(ReadConfigError::NotAConfigFile)?;
        let directory =
            entry.parent().ok_or(ReadConfigError::NotAConfigFile)?;
        let mut contents = String::new();
        open_config_file(entry, &[directory], false)?
            .read_to_string(&mut contents)?;
        let content: ConfigFileContent = format.deserialize(&contents)?;
        Ok(Config {
            mount: MountConfig {
                name: name.to_owned(),
                path: content.path,
                access_mode: content.access_mode,
                storage: content.storage,
            },
            driver: content.driver,
        })
    }
}

#[derive(serde::Deserialize)]
struct ConfigFileContent {
    path: PathBuf,
    #[serde(default = "default_access_mode")]
    access_mode: AccessMode,
    storage: Box<dyn StorageConfig>,
    driver: Option<Box<dyn DriverConfig>>,
}

fn default_access_mode() -> AccessMode {
    AccessMode::ReadWrite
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

impl ReadConfigError {
    pub fn warn(&self, path: &Path) {
        if !matches!(self, Self::NotAConfigFile) {
            tracing::warn!(error = %self, path = %path.display(), "failed to read config");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::create_file_symlink;
    use super::*;
    use crate::{
        ConfigRepository,
        config_repositories::ConfigDir,
        domain::{ConfigUpdate, CredentialEdit, CredentialUpdate},
    };
    use tempfile::TempDir;

    pub fn renewed_config(access_token: &str) -> ConfigUpdate {
        let fields = vec![
            CredentialEdit {
                path: &["access_token"],
                value: Some(access_token.into()),
            },
            CredentialEdit {
                path: &["refresh_token"],
                value: Some("replacement-refresh".into()),
            },
            CredentialEdit {
                path: &["binding", "legacy"],
                value: None,
            },
        ];
        CredentialUpdate {
            generation: 1,
            storage_type: "onedrive",
            fields,
        }
        .into()
    }

    #[test]
    fn read_config_not_a_config_file() {
        let dir = TempDir::new().expect("create temp dir");
        let path = dir.path().join("demo.txt");
        std::fs::write(&path, "not a config").expect("write config");

        assert!(matches!(
            ConfigFile::read(&path),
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
            ConfigFile::read(&path),
            Err(ReadConfigError::CannotDeserialize
                | ReadConfigError::CannotDeserializeAtOffset { .. })
        ));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn saves_symlinked_toml_with_extensionless_target() {
        let directory = TempDir::new().expect("temporary directory");
        let target = directory.path().join("credentials");
        let link = directory.path().join("drive.toml");
        std::fs::write(
            &target,
            "path = '/mnt/demo'\n[storage]\ntype = 'onedrive'\nroot = '/'\nendpoint = 'https://graph.microsoft.com/v1.0'\nclient_id = 'test-client'\naccess_token = 'old'\n",
        )
        .expect("write config");
        create_file_symlink(&target, &link);
        let repository = ConfigDir::new(directory.path().to_path_buf());
        repository
            .update(
                "drive",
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
                }
                .into(),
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
    }

    #[test]
    fn parse_errors_do_not_expose_configuration_secrets() {
        let directory = TempDir::new().expect("temporary directory");
        let path = directory.path().join("drive.toml");
        std::fs::write(&path, "access_token = sentinel-secret")
            .expect("write invalid configuration");
        let error = ConfigFile::read(&path).err().expect("parse failure");
        assert!(matches!(
            error,
            ReadConfigError::CannotDeserializeAtOffset { .. }
        ));
        assert!(!format!("{error:?} {error}").contains("sentinel-secret"));
    }
}

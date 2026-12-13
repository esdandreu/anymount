use std::{collections::BTreeMap, path::PathBuf};

use crate::domain::{Config, ConfigRepository};

mod config_format;
mod read_config;

use config_format::ConfigFormat;
use read_config::{ReadConfigError, read_config};

/// A configuration repository that reads configuration from files within a
/// folder. The name of the file determines the name of the configuration.
#[derive(Debug, Clone)]
pub struct ConfigDir {
    path: PathBuf,
}

impl ConfigDir {
    /// Creates a repository for an explicit configuration directory.
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

/// Returns the default configuration directory for the application.
fn default_config_dir() -> PathBuf {
    match dirs::config_local_dir() {
        Some(config_local_dir) => config_local_dir.join("anymount"),
        None => match std::env::current_dir() {
            Ok(current_dir) => current_dir,
            Err(_) => PathBuf::from("."),
        },
    }
}

impl Default for ConfigDir {
    fn default() -> Self {
        ConfigDir::new(default_config_dir())
    }
}

impl ConfigRepository for ConfigDir {
    type Iter<'a> = ConfigFileIter;
    fn list(&self) -> Self::Iter<'_> {
        match std::fs::read_dir(&self.path) {
            Ok(entries) => {
                let mut paths = BTreeMap::new();
                for entry in entries.filter_map(Result::ok) {
                    let path = entry.path();
                    if ConfigFormat::from_path(&path).is_none() {
                        continue;
                    }
                    let Some(name) =
                        path.file_stem().and_then(|stem| stem.to_str())
                    else {
                        continue;
                    };
                    paths
                        .entry(name.to_owned())
                        .and_modify(|entry: &mut Option<PathBuf>| {
                            if entry.is_some() {
                                tracing::warn!(
                                    name,
                                    "ambiguous configuration name"
                                );
                            }
                            *entry = None;
                        })
                        .or_insert(Some(path));
                }
                ConfigFileIter(
                    paths
                        .into_values()
                        .flatten()
                        .collect::<Vec<_>>()
                        .into_iter(),
                )
            }
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    path = %self.path.display(),
                    "failed to read configuration directory",
                );
                ConfigFileIter(Vec::new().into_iter())
            }
        }
    }
}

pub struct ConfigFileIter(std::vec::IntoIter<PathBuf>);

impl Iterator for ConfigFileIter {
    type Item = Config;

    fn next(&mut self) -> Option<Self::Item> {
        self.0.find_map(|path| match read_config(&path) {
            Ok(config) => Some(config),
            Err(ReadConfigError::NotAConfigFile) => None,
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    path = %path.display(),
                    "failed to read config",
                );
                None
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::ConnectStorageError;
    use tempfile::TempDir;
    use tracing_test::traced_test;

    #[tokio::test(flavor = "current_thread")]
    async fn reads_toml_config_file() {
        let dir = TempDir::new().expect("create temp dir");
        std::fs::write(
            &dir.path().join("demo.toml"),
            r#"
path = "/mnt/test"
[storage]
type = "cannot-connect"
error_message = "toml test"
"#,
        )
        .expect("write toml config");
        let config_dir = ConfigDir::new(dir.path().to_path_buf());
        let mounts = config_dir.list().collect::<Vec<_>>();
        let mount = mounts.into_iter().next().expect("read config").mount;
        assert_eq!(mount.name, "demo");
        match crate::storages::create_connector(
            mount.storage.as_ref(),
            mount.name,
        )
        .expect("storage adapter is registered")
        .connect()
        .await
        {
            Ok(_) => panic!("should not connect"),
            Err(ConnectStorageError::Failed { message, .. }) => {
                assert_eq!(message, "toml test");
            }
            Err(error) => panic!("unexpected connection error: {error}"),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn reads_json_config_file() {
        let dir = TempDir::new().expect("create temp dir");
        std::fs::write(
            &dir.path().join("demo.json"),
            r#"{
    "path": "/mnt/test",
    "storage": {
        "type": "cannot-connect",
        "error_message": "json test"
    }
}"#,
        )
        .expect("write json config");

        let config_dir = ConfigDir::new(dir.path().to_path_buf());
        let mounts = config_dir.list().collect::<Vec<_>>();
        let mount = mounts.into_iter().next().expect("read config").mount;
        assert_eq!(mount.name, "demo");
        match crate::storages::create_connector(
            mount.storage.as_ref(),
            mount.name,
        )
        .expect("storage adapter is registered")
        .connect()
        .await
        {
            Ok(_) => panic!("should not connect"),
            Err(ConnectStorageError::Failed { message, .. }) => {
                assert_eq!(message, "json test");
            }
            Err(error) => panic!("unexpected connection error: {error}"),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn reads_yaml_config_file() {
        let dir = TempDir::new().expect("create temp dir");
        std::fs::write(
            &dir.path().join("demo.yaml"),
            r#"
path: /mnt/test
storage:
  type: cannot-connect
  error_message: yaml test
"#,
        )
        .expect("write yaml config");

        let config_dir = ConfigDir::new(dir.path().to_path_buf());
        let mounts = config_dir.list().collect::<Vec<_>>();
        let mount = mounts.into_iter().next().expect("read config").mount;
        assert_eq!(mount.name, "demo");
        match crate::storages::create_connector(
            mount.storage.as_ref(),
            mount.name,
        )
        .expect("storage adapter is registered")
        .connect()
        .await
        {
            Ok(_) => panic!("should not connect"),
            Err(ConnectStorageError::Failed { message, .. }) => {
                assert_eq!(message, "yaml test");
            }
            Err(error) => panic!("unexpected connection error: {error}"),
        }
    }

    #[test]
    fn lists_configs_in_name_order() {
        let dir = TempDir::new().expect("create temp dir");
        for name in ["zebra", "alpha", "middle"] {
            std::fs::write(
                dir.path().join(format!("{name}.toml")),
                "path = \"/mnt/test\"\n[storage]\ntype = \"empty\"\n",
            )
            .expect("write config");
        }

        let repository = ConfigDir::new(dir.path().to_path_buf());
        let names = repository
            .list()
            .map(|config| config.mount.name)
            .collect::<Vec<_>>();
        assert_eq!(names, ["alpha", "middle", "zebra"]);
    }

    #[test]
    #[traced_test]
    fn excludes_ambiguous_names_even_when_one_file_is_invalid() {
        let dir = TempDir::new().expect("create temp dir");
        std::fs::write(
            dir.path().join("demo.toml"),
            "path = \"/mnt/test\"\n[storage]\ntype = \"empty\"\n",
        )
        .expect("write config");
        std::fs::write(dir.path().join("demo.json"), "invalid")
            .expect("write invalid config");
        std::fs::write(
            dir.path().join("other.toml"),
            "path = \"/mnt/other\"\n[storage]\ntype = \"empty\"\n",
        )
        .expect("write other config");
        std::fs::write(dir.path().join("other.txt"), "ignored")
            .expect("write unrelated file");

        let repository = ConfigDir::new(dir.path().to_path_buf());
        assert!(repository.find("demo").is_err());
        assert!(repository.find("other").is_ok());
        let names = repository
            .list()
            .map(|config| config.mount.name)
            .collect::<Vec<_>>();
        assert_eq!(names, ["other"]);
        assert!(logs_contain("ambiguous configuration name"));
    }

    #[test]
    #[traced_test]
    fn warns_config_errors() {
        let dir = TempDir::new().expect("create temp dir");
        let cases = [
            ("demo.toml", "access_token = sentinel-secret"),
            ("other.json", "{\"access_token\":\"sentinel-secret\",\n ?}"),
            ("third.yaml", "access_token: sentinel-secret\ninvalid: [\n"),
        ];
        for (name, contents) in cases {
            std::fs::write(dir.path().join(name), contents)
                .expect("write invalid config");
        }
        let config = ConfigDir::new(dir.path().to_path_buf());
        assert!(config.list().collect::<Vec<_>>().is_empty());

        for (name, _) in cases {
            let path = dir.path().join(name);
            let error = read_config(&path).err().expect("invalid config");
            match error {
                ReadConfigError::CannotDeserializeAtOffset { offset } => {
                    assert!(offset > 0);
                }
                ReadConfigError::CannotDeserializeAtLine { line, column } => {
                    assert!(line > 0);
                    assert!(column > 0);
                }
                _ => panic!("missing diagnostic location: {error}"),
            }
            assert!(std::error::Error::source(&error).is_none());
            assert!(!format!("{error:?} {error}").contains("sentinel-secret"));
            logs_assert(|lines| {
                if lines.iter().any(|line| {
                    line.contains("failed to read config")
                        && line.contains(name)
                        && line.contains(&error.to_string())
                }) {
                    Ok(())
                } else {
                    Err(format!("missing warning for {name}"))
                }
            });
        }
        assert!(!logs_contain("sentinel-secret"));
    }
}

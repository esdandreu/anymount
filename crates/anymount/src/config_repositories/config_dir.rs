use std::{collections::BTreeMap, path::PathBuf};

use async_trait::async_trait;

use crate::domain::{
    Config, ConfigLookupError, ConfigRepository, ConfigUpdate,
    ConfigUpdateError,
};

mod config_file;
mod config_format;

use config_file::ConfigFile;
use config_format::ConfigFormat;

/// Stores named configurations in a directory.
///
/// [`ConfigRepository::update`] requires a Tokio runtime. Without one, it returns
/// [`ConfigUpdateError::Failed`] without changing the configuration. Reading
/// configurations does not require a runtime.
///
/// Updates reject YAML numbers that cannot be round-tripped safely.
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

#[async_trait(?Send)]
impl ConfigRepository for ConfigDir {
    fn list(&self) -> Box<dyn Iterator<Item = Config> + '_> {
        Box::new(
            self.entries()
                .into_values()
                .flatten()
                .filter_map(|path| Self::read(path).ok()),
        )
    }

    fn find(&self, name: &str) -> Result<Config, ConfigLookupError> {
        Self::read(self.named_path(name)?)
    }

    async fn update(
        &self,
        name: &str,
        update: ConfigUpdate,
    ) -> Result<(), ConfigUpdateError> {
        if update.is_empty() {
            return Err(ConfigUpdateError::Failed);
        }
        let handle = tokio::runtime::Handle::try_current()
            .map_err(|_| ConfigUpdateError::Failed)?;
        let repository = self.clone();
        let name = name.to_owned();
        handle
            .spawn_blocking(move || {
                repository
                    .named_path(&name)
                    .and_then(Self::resolve)
                    .map_err(|_| ConfigUpdateError::Failed)?
                    .patch(update)
            })
            .await
            .map_err(|_| ConfigUpdateError::Failed)?
    }
}

impl Default for ConfigDir {
    fn default() -> Self {
        ConfigDir::new(default_config_dir())
    }
}

impl ConfigDir {
    fn named_path(&self, name: &str) -> Result<PathBuf, ConfigLookupError> {
        self.entries().remove(name).flatten().ok_or_else(|| {
            ConfigLookupError::NotFound {
                name: name.to_owned(),
            }
        })
    }

    fn entries(&self) -> BTreeMap<String, Option<PathBuf>> {
        let paths = match std::fs::read_dir(&self.path) {
            Ok(paths) => paths,
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    path = %self.path.display(),
                    "failed to read configuration directory",
                );
                return BTreeMap::new();
            }
        };
        let mut entries: BTreeMap<String, Option<PathBuf>> = BTreeMap::new();
        for entry in paths.filter_map(Result::ok) {
            let path = entry.path();
            if ConfigFormat::from_path(&path).is_none() {
                continue;
            }
            let Some(name) = path.file_stem().and_then(|stem| stem.to_str())
            else {
                continue;
            };
            entries
                .entry(name.to_owned())
                .and_modify(|entry| {
                    if entry.take().is_some() {
                        tracing::warn!(name, "ambiguous configuration name");
                    }
                })
                .or_insert(Some(path));
        }
        entries
    }

    fn resolve(path: PathBuf) -> Result<ConfigFile, ConfigLookupError> {
        ConfigFile::resolve(path)
            .inspect_err(|(path, error)| error.warn(path))
            .map_err(|_| ConfigLookupError::Invalid)
    }

    fn read(path: PathBuf) -> Result<Config, ConfigLookupError> {
        ConfigFile::read(&path)
            .inspect_err(|error| error.warn(&path))
            .map_err(|_| ConfigLookupError::Invalid)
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

#[cfg(test)]
mod tests {
    use super::config_file::ReadConfigError;
    use super::*;
    use crate::domain::{
        ConnectStorageError, StartWriteFileError, StoragePath,
    };
    use std::path::Path;
    use tempfile::TempDir;
    use tracing_test::traced_test;

    #[tokio::test(flavor = "current_thread")]
    async fn listing_returns_full_config() {
        use crate::test_utils::mocks::NoOpDriverConfig;

        let directory = tempfile::TempDir::new().expect("temporary directory");
        std::fs::write(
            directory.path().join("drive.json"),
            r#"{
                "path":"/mnt/drive",
                "storage":{"type":"cannot-connect","error_message":"listed settings"},
                "driver":{"type":"no-op"}
            }"#,
        )
        .expect("write configuration");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        let listed = repository.list().next().expect("listed config");
        let found = repository.find("drive").expect("named lookup");
        assert_eq!(found.mount.name, "drive");
        assert_eq!(listed.mount.name, "drive");
        assert_eq!(listed.mount.path, Path::new("/mnt/drive"));
        assert_eq!(
            listed.driver.expect("listed driver settings").kind(),
            std::any::type_name::<NoOpDriverConfig>()
        );
        assert!(matches!(
            listed.mount.storage
                .create_connector(listed.mount.name, listed.mount.read_only)
                .expect("create connector")
                .connect().await,
            Err(ConnectStorageError::Failed { message, .. }) if message == "listed settings"
        ));
    }

    #[test]
    fn update_without_tokio_leaves_configuration_unchanged() {
        let directory = TempDir::new().expect("temporary directory");
        let file = directory.path().join("drive.json");
        let original = r#"{
            "path":"/mnt/drive",
            "storage":{"type":"cannot-connect","error_message":"test settings"}
        }"#;
        std::fs::write(&file, original).expect("write configuration");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        let mut update = ConfigUpdate::default();
        update.mount.path = Some(PathBuf::from("/mnt/updated"));

        assert_eq!(
            futures::executor::block_on(repository.update("drive", update)),
            Err(ConfigUpdateError::Failed)
        );
        assert_eq!(
            std::fs::read_to_string(&file).expect("read configuration"),
            original
        );
    }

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
        let listed = config_dir.list().next().expect("read config");
        assert_eq!(listed.mount.name, "demo");
        let mount = config_dir.find("demo").expect("read named config").mount;
        match mount
            .storage
            .create_connector(mount.name, mount.read_only)
            .expect("create connector")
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
        let listed = config_dir.list().next().expect("read config");
        assert_eq!(listed.mount.name, "demo");
        let mount = config_dir.find("demo").expect("read named config").mount;
        match mount
            .storage
            .create_connector(mount.name, mount.read_only)
            .expect("create connector")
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
        let listed = config_dir.list().next().expect("read config");
        assert_eq!(listed.mount.name, "demo");
        let mount = config_dir.find("demo").expect("read named config").mount;
        match mount
            .storage
            .create_connector(mount.name, mount.read_only)
            .expect("create connector")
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

    #[tokio::test(flavor = "current_thread")]
    async fn read_only_mount_cannot_write_to_a_writable_local_folder() {
        let dir = TempDir::new().expect("create temp dir");
        let root = dir.path().join("files");
        std::fs::create_dir(&root).expect("create local folder");
        let settings = serde_json::json!({
            "path": "/mnt/test",
            "read_only": true,
            "storage": { "type": "local", "path": root }
        });
        let file = dir.path().join("demo.json");
        std::fs::write(&file, settings.to_string()).expect("write config");
        let config_dir = ConfigDir::new(dir.path().to_path_buf());
        let mount = config_dir.find("demo").expect("saved config").mount;
        let connector = mount
            .storage
            .create_connector(mount.name, mount.read_only)
            .expect("connector");
        let storage = connector.connect().await.expect("local storage");
        let path =
            StoragePath::try_from(PathBuf::from("new.txt")).expect("file path");
        assert!(matches!(
            storage.start_write_file(path).await,
            Err(StartWriteFileError::PermissionDenied)
        ));

        let mut misplaced = settings;
        misplaced
            .as_object_mut()
            .expect("settings")
            .remove("read_only");
        misplaced["storage"]["read_only"] = true.into();
        std::fs::write(file, misplaced.to_string())
            .expect("write misplaced setting");
        assert!(matches!(
            config_dir.find("demo"),
            Err(ConfigLookupError::Invalid)
        ));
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
            .map(|record| record.mount.name)
            .collect::<Vec<_>>();
        assert_eq!(names, ["alpha", "middle", "zebra"]);
    }

    #[test]
    #[traced_test]
    fn dangling_alias_is_skipped_when_listing_and_invalid_when_found() {
        let directory = TempDir::new().expect("temporary directory");
        create_file_symlink(
            &directory.path().join("missing.json"),
            &directory.path().join("dangling.json"),
        );
        let repository = ConfigDir::new(directory.path().to_path_buf());

        assert!(repository.list().next().is_none());
        assert!(logs_contain("dangling.json"));
        assert!(matches!(
            repository.find("dangling"),
            Err(ConfigLookupError::Invalid)
        ));
        logs_assert(|lines| {
            let warnings = lines
                .iter()
                .filter(|line| {
                    line.contains("failed to read config")
                        && line.contains("dangling.json")
                })
                .count();
            if warnings == 2 {
                Ok(())
            } else {
                Err(format!("expected one warning per lookup, got {warnings}"))
            }
        });
    }

    pub fn create_file_symlink(target: &Path, link: &Path) {
        #[cfg(unix)]
        use std::os::unix::fs::symlink as symlink_file;
        #[cfg(windows)]
        use std::os::windows::fs::symlink_file;

        symlink_file(target, link)
            .expect("create a file symlink (Windows requires Developer Mode or symlink privilege)");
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
            .map(|record| record.mount.name)
            .collect::<Vec<_>>();
        assert_eq!(names, ["other"]);
        assert!(logs_contain("ambiguous configuration name"));

        std::fs::write(
            dir.path().join("demo.json"),
            r#"{"path":"/mnt/second","storage":{"type":"empty"}}"#,
        )
        .expect("write valid duplicate");
        for name in ["demo", "missing"] {
            assert!(matches!(
                repository.find(name),
                Err(ConfigLookupError::NotFound { name: rejected }) if rejected == name
            ));
        }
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
            let error = ConfigFile::read(&path).err().expect("invalid config");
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

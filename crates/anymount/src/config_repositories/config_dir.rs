#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::{
    domain::{Config, ConfigLookupError, ConfigRepository},
    loaded_config::{LoadedConfig, OwnershipGuard},
};

mod config_file;
mod config_format;

use config_file::{ConfigFile, ReadConfigError};
use config_format::ConfigFormat;

/// Lists configurations and opens named records under an exclusive lock.
#[derive(Clone)]
pub struct ConfigDir {
    path: PathBuf,
}

impl ConfigDir {
    /// Creates a repository for an explicit configuration directory.
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

impl ConfigRepository for ConfigDir {
    type Record = LoadedConfig;

    fn list(&self) -> Box<dyn Iterator<Item = Config> + '_> {
        Box::new(self.entries().into_values().flatten().filter_map(|path| {
            let file = ConfigFile::resolve(path)
                .inspect_err(|(path, error)| error.warn(path))
                .ok()?;
            file.read()
                .inspect_err(|error| error.warn(&file.entry))
                .ok()
        }))
    }

    fn find(&self, name: &str) -> Result<LoadedConfig, ConfigLookupError> {
        let path = self.entries().remove(name).flatten().ok_or_else(|| {
            ConfigLookupError::NotFound {
                name: name.to_owned(),
            }
        })?;
        Self::load(path)
    }
}

impl Default for ConfigDir {
    fn default() -> Self {
        ConfigDir::new(default_config_dir())
    }
}

impl std::fmt::Debug for ConfigDir {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfigDir")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl ConfigDir {
    fn entries(&self) -> BTreeMap<String, Option<PathBuf>> {
        let paths = match self.path.canonicalize().and_then(std::fs::read_dir) {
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
                    if entry.is_some() {
                        tracing::warn!(name, "ambiguous configuration name");
                    }
                    *entry = None;
                })
                .or_insert(Some(path));
        }
        entries
    }

    fn load(path: PathBuf) -> Result<LoadedConfig, ConfigLookupError> {
        let file = ConfigFile::resolve(path)
            .inspect_err(|(path, error)| error.warn(path))
            .map_err(|_| ConfigLookupError::Invalid)?;
        let guard: OwnershipGuard = Arc::new(ConfigOwnership {
            file: lock_target(&file.target)?,
        });
        if file.entry.canonicalize().ok().as_ref() != Some(&file.target) {
            return Err(ConfigLookupError::Invalid);
        }
        let config = file
            .read_for_ownership()
            .inspect_err(|error| error.warn(&file.entry))
            .map_err(|_| ConfigLookupError::Invalid)?;
        let identity = file.target.to_string_lossy().into_owned();
        LoadedConfig::new_owned(config, identity, guard)
            .map_err(|_| ReadConfigError::CannotInitializeConnector)
            .inspect_err(|error| error.warn(&file.entry))
            .map_err(|_| ConfigLookupError::Invalid)
    }
}

#[derive(Debug)]
struct ConfigOwnership {
    file: File,
}

impl Drop for ConfigOwnership {
    fn drop(&mut self) {
        // A fork can briefly inherit the descriptor before close-on-exec.
        let _ = self.file.unlock();
    }
}

fn lock_target(target: &Path) -> Result<File, ConfigLookupError> {
    #[cfg(windows)]
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    #[cfg(windows)]
    use windows::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
    };

    let mut name = target.as_os_str().to_os_string();
    name.push(".anymount.lock");
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    options
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    #[cfg(windows)]
    options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0);

    let file = options
        .open(PathBuf::from(name))
        .map_err(|_| ConfigLookupError::Unavailable)?;
    let metadata = file
        .metadata()
        .map_err(|_| ConfigLookupError::Unavailable)?;
    if !metadata.is_file() {
        return Err(ConfigLookupError::Unavailable);
    }
    #[cfg(windows)]
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(ConfigLookupError::Unavailable);
    }
    file.try_lock().map_err(|error| match error {
        std::fs::TryLockError::WouldBlock => ConfigLookupError::Busy,
        std::fs::TryLockError::Error(_) => ConfigLookupError::Unavailable,
    })?;
    Ok(file)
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
    use super::*;
    use crate::domain::ConnectStorageError;
    use std::rc::Rc;
    use tempfile::TempDir;
    use tracing_test::traced_test;

    #[tokio::test]
    async fn oauth_mount_requires_repository_ownership() {
        use crate::mount::MountError;

        let directory = TempDir::new().expect("directory");
        let path = directory.path().join("workspace.json");
        std::fs::write(
            &path,
            r#"{
                "path": "workspace",
                "storage": {"type":"test","bucket":"bucket","username":"user","password":"secret"},
                "driver": {"type":"test-connecting"}
            }"#,
        )
        .expect("write config");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        let file = ConfigFile::resolve(path).expect("resolve workspace");
        let open_record = || {
            LoadedConfig::new(
                file.read().expect("read workspace"),
                file.target.to_string_lossy().into_owned(),
            )
            .expect("load workspace")
        };
        assert!(
            open_record()
                .connector()
                .expect("open connector")
                .connect()
                .await
                .is_ok()
        );
        assert!(matches!(
            open_record().mount().await,
            Err(MountError::Unowned)
        ));
        let owned = repository
            .find("workspace")
            .expect("unowned attempt did not acquire the record");
        let mount = owned.mount().await.expect("authorized mount");
        drop(owned);
        mount.disconnect().await.expect("disconnect mount");
        assert!(matches!(
            repository.find("workspace"),
            Err(ConfigLookupError::Busy)
        ));
        drop(mount);
        assert!(repository.find("workspace").is_ok());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn named_records_do_not_require_provider_authorization() {
        let directory = tempfile::TempDir::new().expect("temporary directory");
        std::fs::write(
            directory.path().join("local.json"),
            r#"{"path":"/mnt/local","storage":{"type":"empty"}}"#,
        )
        .expect("write local configuration");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        let record =
            repository.find("local").expect("load local configuration");
        assert!(
            record
                .connector()
                .expect("open connector")
                .authorization()
                .is_none()
        );
        assert!(
            record
                .connector()
                .expect("open connector")
                .connect()
                .await
                .is_ok()
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn listing_returns_full_config_without_taking_the_record_lock() {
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
        let record = repository.find("drive").expect("owned record");
        assert_eq!(listed.mount.name, "drive");
        assert_eq!(listed.mount.path, Path::new("/mnt/drive"));
        assert_eq!(
            listed.driver.expect("listed driver settings").kind(),
            std::any::type_name::<NoOpDriverConfig>()
        );
        assert!(matches!(
            listed.mount.storage.create_connector(listed.mount.name).connect().await,
            Err(ConnectStorageError::Failed { message, .. }) if message == "listed settings"
        ));
        let connector = Rc::clone(record.connector().expect("open connector"));
        drop(record);
        assert!(matches!(
            repository.find("drive"),
            Err(ConfigLookupError::Busy)
        ));
        drop(connector);
        assert!(repository.find("drive").is_ok());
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
        let record = config_dir.find("demo").expect("owned config");
        match record.connector().expect("open connector").connect().await {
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
        let record = config_dir.find("demo").expect("owned config");
        match record.connector().expect("open connector").connect().await {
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
        let record = config_dir.find("demo").expect("owned config");
        match record.connector().expect("open connector").connect().await {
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
            .map(|record| record.mount.name)
            .collect::<Vec<_>>();
        assert_eq!(names, ["alpha", "middle", "zebra"]);
    }

    #[test]
    fn rejects_hard_linked_configurations_for_ownership() {
        let directory = TempDir::new().expect("temporary directory");
        let original = directory.path().join("drive.json");
        let alias = directory.path().join("alias.json");
        std::fs::write(
            &original,
            r#"{"path":"/mnt/drive","storage":{"type":"empty"}}"#,
        )
        .expect("write config");
        std::fs::hard_link(&original, &alias).expect("hard link");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        let names: Vec<_> =
            repository.list().map(|config| config.mount.name).collect();
        assert_eq!(names, ["alias", "drive"]);
        for name in ["drive", "alias"] {
            assert!(matches!(
                repository.find(name),
                Err(ConfigLookupError::Invalid)
            ));
        }
        std::fs::remove_file(alias).expect("remove alias");
        assert!(repository.find("drive").is_ok());
    }

    #[test]
    #[traced_test]
    fn dangling_alias_is_skipped_when_listing_and_invalid_when_opened() {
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

    #[test]
    fn canonical_aliases_exclude_other_owners_and_release_after_last_handle() {
        let directory = TempDir::new().expect("temporary directory");
        let target = directory.path().join("drive.json");
        std::fs::write(
            &target,
            r#"{"path":"/mnt/drive","storage":{"type":"empty"}}"#,
        )
        .expect("write config");
        create_file_symlink(&target, &directory.path().join("alias.json"));
        let first = ConfigDir::new(directory.path().to_path_buf());
        let second = ConfigDir::new(directory.path().to_path_buf());
        let record = first.find("drive").expect("first owner");
        let connector = Rc::clone(record.connector().expect("open connector"));

        assert!(matches!(second.find("alias"), Err(ConfigLookupError::Busy)));
        assert_eq!(second.list().count(), 2);
        drop(record);
        assert!(matches!(second.find("alias"), Err(ConfigLookupError::Busy)));
        drop(connector);
        let alias = second.find("alias").expect("reacquire through alias");
        assert_eq!(alias.config().mount.name, "alias");
        assert!(matches!(first.find("drive"), Err(ConfigLookupError::Busy)));
        drop(alias);
        assert!(first.find("drive").is_ok());
    }

    #[test]
    fn rejects_symlinks_as_lock_files() {
        let directory = TempDir::new().expect("temporary directory");
        std::fs::write(
            directory.path().join("drive.json"),
            r#"{"path":"/mnt/drive","storage":{"type":"empty"}}"#,
        )
        .expect("write config");
        let target = directory.path().join("other.lock");
        File::create(&target).expect("create unrelated file");
        let lock_path = directory.path().join("drive.json.anymount.lock");
        create_file_symlink(&target, &lock_path);

        let repository = ConfigDir::new(directory.path().to_path_buf());
        assert!(matches!(
            repository.find("drive"),
            Err(ConfigLookupError::Unavailable)
        ));
        std::fs::remove_file(lock_path).expect("remove symlink");
        assert!(repository.find("drive").is_ok());
    }

    fn create_file_symlink(target: &Path, link: &Path) {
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
            let error = ConfigFile::resolve(path)
                .expect("config file")
                .read()
                .err()
                .expect("invalid config");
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

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;

use crate::domain::{
    Config, ConfigLookupError, ConfigRepository, ConfigUpdate,
    ConfigUpdateError,
};

mod binding;
mod config_file;
mod config_format;

use super::{CredentialBinding, ManagedConfigRepository, OpenConfigError};
use crate::domain::{CredentialEdit, CredentialUpdate};
use config_file::ConfigFile;
use config_format::ConfigFormat;

struct NativeBinding {
    inner: Arc<NativeBindingInner>,
}

struct NativeBindingInner {
    repository: ConfigDir,
    name: String,
    source: PathBuf,
    entry: PathBuf,
    revision: Mutex<NativeRevision>,
    anchor: binding::FileId,
    _source_file: std::fs::File,
    _owner: std::fs::File,
}

struct NativeRevision {
    storage: serde_json::Value,
    generation: Option<u64>,
    pending: Option<std::fs::File>,
}

#[async_trait(?Send)]
impl ManagedConfigRepository for ConfigDir {
    async fn open_credentials(
        &self,
        name: &str,
    ) -> Result<(Config, Arc<dyn CredentialBinding>), OpenConfigError> {
        let handle = tokio::runtime::Handle::try_current()
            .map_err(|_| OpenConfigError::Failed)?;
        let repository = self.clone();
        let name = name.to_owned();
        handle
            .spawn_blocking(move || {
                let file = ConfigDir::resolve(repository.named_path(&name)?)?;
                let owner = binding::owner(&file.target).map_err(|error| {
                    if error.kind() == std::io::ErrorKind::WouldBlock {
                        OpenConfigError::InUse
                    } else {
                        OpenConfigError::Failed
                    }
                })?;
                let mut guard = binding::transaction(&file.target)
                    .map_err(|_| OpenConfigError::Failed)?;
                if repository.named_path(&name)? != file.entry {
                    return Err(OpenConfigError::Failed);
                }
                let (source_file, contents) =
                    file.document().map_err(|_| OpenConfigError::Failed)?;
                let identity = config_file::file_identity(&source_file)
                    .map_err(|_| OpenConfigError::Failed)?;
                let anchor = identity;
                binding::record(&mut guard, anchor, identity)
                    .map_err(|_| OpenConfigError::Failed)?;
                let config = file
                    .config(&contents)
                    .map_err(|_| OpenConfigError::Failed)?;
                let revision = file
                    .storage_revision(&contents)
                    .map_err(|_| OpenConfigError::Failed)?;
                let binding = NativeBinding {
                    inner: Arc::new(NativeBindingInner {
                        repository,
                        name,
                        source: file.target,
                        entry: file.entry,
                        revision: Mutex::new(NativeRevision {
                            storage: revision,
                            generation: None,
                            pending: None,
                        }),
                        anchor,
                        _source_file: source_file,
                        _owner: owner,
                    }),
                };
                Ok((config, Arc::new(binding) as Arc<dyn CredentialBinding>))
            })
            .await
            .map_err(|_| OpenConfigError::Failed)?
    }
}

#[async_trait(?Send)]
impl CredentialBinding for NativeBinding {
    async fn save(
        &self,
        update: &CredentialUpdate,
    ) -> Result<(), ConfigUpdateError> {
        let handle = tokio::runtime::Handle::try_current()
            .map_err(|_| ConfigUpdateError::Failed)?;
        let inner = Arc::clone(&self.inner);
        let update = CredentialUpdate {
            generation: update.generation,
            storage_type: update.storage_type,
            fields: update
                .fields
                .iter()
                .map(|field| CredentialEdit {
                    path: field.path,
                    value: field.value.clone(),
                })
                .collect(),
        };
        handle
            .spawn_blocking(move || {
                let mut revision = inner
                    .revision
                    .lock()
                    .map_err(|_| ConfigUpdateError::Failed)?;
                if revision
                    .generation
                    .is_some_and(|generation| update.generation < generation)
                {
                    return Err(ConfigUpdateError::Conflict);
                }
                let generation = update.generation;
                let mut guard = binding::transaction(&inner.source)
                    .map_err(|_| ConfigUpdateError::Failed)?;
                let entry = inner
                    .repository
                    .named_path(&inner.name)
                    .map_err(|_| ConfigUpdateError::Conflict)?;
                if entry != inner.entry {
                    return Err(ConfigUpdateError::Conflict);
                }
                let file = ConfigDir::resolve(entry)
                    .map_err(|_| ConfigUpdateError::Conflict)?;
                if file.target != inner.source {
                    return Err(ConfigUpdateError::Conflict);
                }
                if let Some(pending) = &revision.pending {
                    let (current, contents) = file.document()?;
                    let current_id = config_file::file_identity(&current)
                        .map_err(|_| ConfigUpdateError::Failed)?;
                    let pending_id = config_file::file_identity(pending)
                        .map_err(|_| ConfigUpdateError::Failed)?;
                    if current_id != pending_id
                        || file.storage_revision(&contents)? != revision.storage
                        || binding::stamp(&mut guard)
                            .map_err(|_| ConfigUpdateError::Failed)?
                            .is_some_and(|(anchor, latest)| {
                                latest == current_id && anchor != inner.anchor
                            })
                    {
                        return Err(ConfigUpdateError::Conflict);
                    }
                    binding::record(&mut guard, inner.anchor, current_id)
                        .map_err(|_| {
                            ConfigUpdateError::DurabilityUnconfirmed
                        })?;
                    revision.pending = None;
                }
                let next_revision = std::cell::RefCell::new(None);
                let result = file.patch_guarded(
                    &mut guard,
                    |contents, anchor| {
                        if anchor != inner.anchor
                            || file.storage_revision(contents)?
                                != revision.storage
                        {
                            return Err(ConfigUpdateError::Conflict);
                        }
                        Ok(update.into())
                    },
                    |replacement, latest| {
                        *next_revision.borrow_mut() = file
                            .storage_revision(replacement)
                            .ok()
                            .map(|storage| (storage, latest));
                    },
                );
                if let Some((next, latest)) = next_revision.into_inner() {
                    revision.storage = next;
                    revision.generation = Some(generation);
                    if result == Err(ConfigUpdateError::DurabilityUnconfirmed) {
                        revision.pending =
                            file.document().ok().and_then(|(source, _)| {
                                (config_file::file_identity(&source).ok()
                                    == Some(latest))
                                .then_some(source)
                            });
                    }
                }
                result
            })
            .await
            .map_err(|_| ConfigUpdateError::Failed)?
    }
}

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
    use crate::domain::ConnectStorageError;
    use std::path::Path;
    use tempfile::TempDir;
    use tracing_test::traced_test;

    fn managed_update(value: &str) -> CredentialUpdate {
        CredentialUpdate {
            generation: 1,
            storage_type: "cannot-connect",
            fields: vec![CredentialEdit {
                path: &["error_message"],
                value: Some(serde_json::Value::String(value.to_owned())),
            }],
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn managed_save_detects_changed_credentials_and_recreated_record() {
        let directory = TempDir::new().expect("temporary directory");
        let path = directory.path().join("drive.json");
        let original = r#"{"path":"/old","storage":{"type":"cannot-connect","error_message":"old"}}"#;
        std::fs::write(&path, original).expect("write config");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        let (_, binding) =
            repository.open_credentials("drive").await.expect("open");
        std::fs::write(&path, original.replace("\"old\"}}", "\"other\"}}"))
            .expect("change credentials");
        assert_eq!(
            binding.save(&managed_update("new")).await,
            Err(ConfigUpdateError::Conflict)
        );
        std::fs::remove_file(&path).expect("remove");
        std::fs::write(&path, original.replace("\"old\"}}", "\"recreated\"}}"))
            .expect("recreate");
        assert_eq!(
            binding.save(&managed_update("new")).await,
            Err(ConfigUpdateError::Conflict)
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn managed_save_rejects_identical_replacement() {
        let directory = TempDir::new().expect("temporary directory");
        let path = directory.path().join("drive.json");
        let original = r#"{"path":"/old","storage":{"type":"cannot-connect","error_message":"old"}}"#;
        std::fs::write(&path, original).expect("write config");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        let (_, binding) =
            repository.open_credentials("drive").await.expect("open");
        std::fs::rename(&path, directory.path().join("original"))
            .expect("rename");
        std::fs::write(&path, original).expect("replace");
        assert_eq!(
            binding.save(&managed_update("new")).await,
            Err(ConfigUpdateError::Conflict)
        );
        assert_eq!(std::fs::read_to_string(path).expect("read"), original);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn uncertain_retry_rejects_newer_grant() {
        let directory = TempDir::new().expect("temporary directory");
        let path = directory.path().join("drive.json");
        std::fs::write(&path, r#"{"path":"/old","storage":{"type":"cannot-connect","error_message":"old"}}"#).expect("write");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        let file = ConfigDir::resolve(path.clone()).expect("resolve");
        let owner = binding::owner(&path).expect("owner");
        let mut guard = binding::transaction(&path).expect("transaction");
        let (source, contents) = file.document().expect("document");
        let anchor = config_file::file_identity(&source).expect("identity");
        binding::record(&mut guard, anchor, anchor).expect("stamp");
        let revision = file.storage_revision(&contents).expect("revision");
        drop(guard);
        let managed = NativeBinding {
            inner: Arc::new(NativeBindingInner {
                repository: repository.clone(),
                name: "drive".into(),
                source: file.target.clone(),
                entry: file.entry.clone(),
                revision: Mutex::new(NativeRevision {
                    storage: revision,
                    generation: None,
                    pending: None,
                }),
                anchor,
                _source_file: source,
                _owner: owner,
            }),
        };
        managed
            .save(&managed_update("applied"))
            .await
            .expect("save");
        {
            let mut revision = managed.inner.revision.lock().expect("revision");
            revision.pending =
                Some(std::fs::File::open(&path).expect("pin applied"));
        }
        let mut guard =
            binding::transaction(&file.target).expect("transaction");
        use std::io::Write;
        guard.set_len(0).expect("invalidate stamp");
        guard.flush().expect("flush");
        drop(guard);
        managed
            .save(&managed_update("applied"))
            .await
            .expect("recover uncertain save");
        {
            let mut revision = managed.inner.revision.lock().expect("revision");
            revision.pending =
                Some(std::fs::File::open(&path).expect("pin applied"));
        }
        repository
            .update("drive", managed_update("newer").into())
            .await
            .expect("newer grant");
        assert_eq!(
            managed.save(&managed_update("applied")).await,
            Err(ConfigUpdateError::Conflict)
        );
        let document: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).expect("read"))
                .expect("json");
        assert_eq!(document["storage"]["error_message"], "newer");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn managed_save_preserves_unrelated_changes() {
        let directory = TempDir::new().expect("temporary directory");
        let path = directory.path().join("drive.json");
        std::fs::write(&path, r#"{"path":"/old","storage":{"type":"cannot-connect","error_message":"old"}}"#).expect("write");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        let (_, binding) =
            repository.open_credentials("drive").await.expect("open");
        let mut update = ConfigUpdate::default();
        update.mount.path = Some(PathBuf::from("/new"));
        repository
            .update("drive", update)
            .await
            .expect("update path");
        binding.save(&managed_update("new")).await.expect("save");
        let document: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).expect("read"))
                .expect("json");
        assert_eq!(document["path"], "/new");
        assert_eq!(document["storage"]["error_message"], "new");
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn managed_alias_ownership_and_retarget() {
        let directory = TempDir::new().expect("temporary directory");
        let first = directory.path().join("first.json");
        let second = directory.path().join("second.json");
        let alias = directory.path().join("alias.json");
        let contents = r#"{"path":"/old","storage":{"type":"cannot-connect","error_message":"old"}}"#;
        std::fs::write(&first, contents).expect("first");
        std::fs::write(&second, contents).expect("second");
        std::os::unix::fs::symlink(&first, &alias).expect("alias");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        let (_, binding) =
            repository.open_credentials("alias").await.expect("open");
        assert!(matches!(
            repository.open_credentials("first").await,
            Err(OpenConfigError::InUse)
        ));
        std::fs::remove_file(&alias).expect("remove alias");
        std::os::unix::fs::symlink(&second, &alias).expect("retarget");
        assert_eq!(
            binding.save(&managed_update("new")).await,
            Err(ConfigUpdateError::Conflict)
        );
        assert_eq!(std::fs::read_to_string(second).expect("read"), contents);
    }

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
            listed.mount.storage.create_connector(listed.mount.name).connect().await,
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
        match mount.storage.create_connector(mount.name).connect().await {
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
        match mount.storage.create_connector(mount.name).connect().await {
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
        match mount.storage.create_connector(mount.name).connect().await {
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

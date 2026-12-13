#[cfg(test)]
use crate::drivers::OpenedConnector;
use crate::drivers::OwnershipGuard;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
};

use crate::{
    domain::{
        AuthorizationError, Config, ConfigLookupError, ConfigMetadata,
        ConfigRepository, CredentialUpdate, RecordCredentialUpdate,
        SaveCredentialsError,
    },
    loaded_config::{ConfigRecordId, LoadedConfig},
};
use async_trait::async_trait;

mod config_file;
mod config_format;

use config_file::{ConfigFile, ReadConfigError};
use config_format::ConfigFormat;

/// Reads named configurations and preserves their format when saving credentials.
///
/// Clones accept the same loaded record IDs. Saves run on Tokio's blocking pool.
#[derive(Clone)]
pub struct ConfigDir {
    path: PathBuf,
    records: Arc<Mutex<Vec<Arc<Record>>>>,
}

impl ConfigDir {
    /// Creates a repository for an explicit configuration directory.
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            records: Arc::default(),
        }
    }
}

#[async_trait(?Send)]
impl ConfigRepository for ConfigDir {
    type Record = LoadedConfig;
    type RecordId = ConfigRecordId;

    fn list(&self) -> Box<dyn Iterator<Item = ConfigMetadata> + '_> {
        Box::new(self.entries().into_values().flatten().filter_map(|path| {
            let file = ConfigFile::resolve(path)
                .inspect_err(|(path, error)| error.warn(path))
                .ok()?;
            file.read()
                .inspect_err(|error| error.warn(&file.entry))
                .ok()
                .map(ConfigMetadata::from)
        }))
    }

    fn find(&self, name: &str) -> Result<LoadedConfig, ConfigLookupError> {
        let path = self.entries().remove(name).flatten().ok_or_else(|| {
            ConfigLookupError::NotFound {
                name: name.to_owned(),
            }
        })?;
        self.load(path)
    }

    async fn save_credentials(
        &self,
        snapshot: RecordCredentialUpdate<ConfigRecordId>,
    ) -> Result<Option<u64>, SaveCredentialsError> {
        self.record(&snapshot.record)?
            .persist(snapshot.record, snapshot.update)
            .await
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
        self.records
            .lock()
            .expect("loaded records")
            .retain(|record| record.id.strong_count() != 0);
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

    fn load(&self, path: PathBuf) -> Result<LoadedConfig, ConfigLookupError> {
        self.load_with(path, LoadedConfig::new_owned)
    }

    #[cfg(test)]
    pub fn load_test_record(
        &self,
        path: PathBuf,
        connector: Arc<crate::storages::onedrive::OneDriveConnector>,
    ) -> Result<LoadedConfig, ConfigLookupError> {
        self.load_with(path, |mut config, _, guard| {
            config.driver =
                Some(Box::new(crate::test_utils::mocks::WorkerDriverConfig));
            connector.retain_ownership(Arc::clone(&guard));
            let open = Box::new(move || {
                Ok(OpenedConnector {
                    connector: std::rc::Rc::new(connector.as_ref().clone()),
                    observe: None,
                })
            });
            Ok(LoadedConfig::new_owned_for_test(config, open, guard))
        })
    }

    fn load_with(
        &self,
        path: PathBuf,
        open_record: impl FnOnce(
            Config,
            String,
            OwnershipGuard,
        )
            -> Result<LoadedConfig, AuthorizationError>,
    ) -> Result<LoadedConfig, ConfigLookupError> {
        let file = ConfigFile::resolve(path)
            .inspect_err(|(path, error)| error.warn(path))
            .map_err(|_| ConfigLookupError::Invalid)?;
        let guard: OwnershipGuard = Arc::new(ConfigOwnership {
            file: lock_target(&file.target)?,
        });
        if file.entry.canonicalize().ok().as_ref() != Some(&file.target) {
            return Err(ConfigLookupError::Invalid);
        }
        let (config, contents) = file
            .read_for_ownership()
            .inspect_err(|error| error.warn(&file.entry))
            .map_err(|_| ConfigLookupError::Invalid)?;
        let identity = file.target.to_string_lossy().into_owned();
        let loaded = open_record(config, identity, guard)
            .map_err(|_| ReadConfigError::CannotInitializeConnector)
            .inspect_err(|error| error.warn(&file.entry))
            .map_err(|_| ConfigLookupError::Invalid)?;
        let id = loaded.record_id().expect("owned record");
        self.records
            .lock()
            .expect("loaded records")
            .push(Arc::new(Record {
                id: Arc::downgrade(id),
                file,
                saved: Mutex::new(SavedRecord {
                    contents,
                    generation: None,
                }),
            }));
        Ok(loaded)
    }

    fn record(
        &self,
        id: &ConfigRecordId,
    ) -> Result<Arc<Record>, SaveCredentialsError> {
        self.records
            .lock()
            .map_err(|_| SaveCredentialsError)?
            .iter()
            .find(|record| std::ptr::eq(record.id.as_ptr(), id))
            .cloned()
            .ok_or(SaveCredentialsError)
    }

    #[cfg(test)]
    async fn save_update(
        &self,
        record_id: &ConfigRecordId,
        update: CredentialUpdate,
    ) -> Result<(), SaveCredentialsError> {
        let record = self.record(record_id)?;
        let owner = record.id.upgrade().ok_or(SaveCredentialsError)?;
        record.persist(owner, update).await.map(|_| ())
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

struct Record {
    id: Weak<ConfigRecordId>,
    file: ConfigFile,
    saved: Mutex<SavedRecord>,
}

struct SavedRecord {
    contents: String,
    generation: Option<u64>,
}

impl Record {
    async fn persist(
        self: Arc<Self>,
        owner: Arc<ConfigRecordId>,
        update: CredentialUpdate,
    ) -> Result<Option<u64>, SaveCredentialsError> {
        tokio::task::spawn_blocking(move || {
            let _owner = owner;
            let mut saved =
                self.saved.lock().map_err(|_| SaveCredentialsError)?;
            let generation = update.generation;
            if saved.generation.is_some_and(|last| last >= generation) {
                return Ok(None);
            }
            self.file.patch(&mut saved.contents, update)?;
            saved.generation = Some(generation);
            Ok(Some(generation))
        })
        .await
        .map_err(|_| SaveCredentialsError)?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{ConnectStorageError, StoragePath};
    use crate::storages::onedrive::{FakeOAuthRuntime, OneDriveConfig};
    use std::rc::Rc;
    use tempfile::TempDir;
    use tracing_test::traced_test;

    fn provider_config() -> OneDriveConfig {
        serde_json::from_value(serde_json::json!({
            "root": "/",
            "endpoint": "https://graph.microsoft.com/v1.0",
            "access_token": "old-access",
            "refresh_token": "old-refresh",
            "expires_at": 1
        }))
        .expect("provider configuration")
    }

    fn write_record(directory: &tempfile::TempDir) {
        std::fs::write(directory.path().join("drive.json"),
            r#"{"path":"/mnt/drive","label":"keep","storage":{"type":"onedrive"}}"#)
            .expect("write configuration");
    }

    #[tokio::test]
    async fn oauth_mount_requires_repository_ownership() {
        use crate::connected_mount::{ConnectError, ConnectedMount};
        use crate::domain::{Config, MountConfig, StorageConfig};
        use crate::mount::MountError;
        use crate::test_utils::mocks::WorkerDriverConfig;

        let directory = tempfile::tempdir().expect("directory");
        std::fs::write(
            directory.path().join("workspace.json"),
            r#"{"path":"workspace","storage":{"type":"test","bucket":"bucket","username":"user","password":"secret"}}"#,
        )
        .expect("write config");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        let metadata = repository.list().next().expect("metadata");
        assert_eq!(metadata.name, "workspace");
        let storage: Box<dyn StorageConfig> = serde_json::from_str(
            r#"{"type":"test","bucket":"bucket","username":"user","password":"secret"}"#,
        )
        .expect("storage config");
        let open_record = || {
            LoadedConfig::new(
                Config {
                    driver: Some(Box::new(WorkerDriverConfig)),
                    mount: MountConfig {
                        name: metadata.name.clone(),
                        path: metadata.path.clone(),
                        storage: storage.clone(),
                    },
                },
                "workspace".to_owned(),
            )
            .expect("connector")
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
        assert!(matches!(
            ConnectedMount::connect(
                &open_record(),
                Arc::new(repository.clone())
            )
            .await,
            Err(ConnectError::Mount(MountError::Unowned))
        ));
        let owned = repository
            .find("workspace")
            .expect("unowned attempt did not acquire the record")
            .with_test_driver(Box::new(WorkerDriverConfig));
        assert!(matches!(
            owned.mount().await,
            Err(MountError::RequiresCredentialWatch)
        ));
        let mut mounted =
            ConnectedMount::connect(&owned, Arc::new(repository.clone()))
                .await
                .expect("watched mount");
        mounted.disconnect().await.expect("drain watched mount");
    }

    #[tokio::test]
    async fn disconnected_handle_retains_ownership_until_unregister() {
        use crate::connected_mount::ConnectedMount;
        use crate::test_utils::mocks::WorkerDriverConfig;

        let directory = TempDir::new().expect("directory");
        std::fs::write(
            directory.path().join("workspace.json"),
            r#"{"path":"workspace","storage":{"type":"empty"}}"#,
        )
        .expect("write config");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        let record = repository
            .find("workspace")
            .expect("load record")
            .with_test_driver(Box::new(WorkerDriverConfig));
        let mut mount =
            ConnectedMount::connect(&record, Arc::new(repository.clone()))
                .await
                .expect("mount");
        drop(record);
        mount.disconnect().await.expect("disconnect");
        assert!(matches!(
            repository.find("workspace"),
            Err(ConfigLookupError::Busy)
        ));
        mount.unregister().await.expect("unregister");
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
        assert!(record.record_id().is_some());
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
    async fn listing_is_metadata_and_connector_retains_the_record_lock() {
        let directory = tempfile::TempDir::new().expect("temporary directory");
        write_record(&directory);
        let repository = ConfigDir::new(directory.path().to_path_buf());
        let metadata = repository.list().next().expect("metadata");
        assert_eq!(metadata.name, "drive");
        assert_eq!(metadata.path, Path::new("/mnt/drive"));
        assert!(!metadata.storage_type.is_empty());

        let record = repository.find("drive").expect("owned record");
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
    async fn connections_share_refresh_but_not_independent_record_owners() {
        let directory = tempfile::TempDir::new().expect("temporary directory");
        write_record(&directory);
        let repository = ConfigDir::new(directory.path().to_path_buf());
        let runtime = FakeOAuthRuntime::new(1000);
        runtime.push_json(
            200,
            serde_json::json!({
                "access_token": "new-access", "refresh_token": "new-refresh",
                "token_type": "Bearer", "expires_in": 3600
            }),
        );
        runtime.push_json(200, serde_json::json!({"value": []}));
        runtime.push_json(200, serde_json::json!({"value": []}));
        let connector = runtime
            .connector(
                provider_config(),
                directory
                    .path()
                    .join("drive.json")
                    .canonicalize()
                    .expect("path")
                    .to_string_lossy()
                    .into_owned(),
            )
            .expect("session");
        let independent = runtime
            .connector(provider_config(), "independent-copy".to_owned())
            .expect("independent session");
        let record = repository
            .load_test_record(
                directory.path().join("drive.json"),
                Arc::new(connector),
            )
            .expect("load record with test connector");
        let owner = record.connector().expect("open connector");
        let other = Rc::clone(owner);
        let first = owner.connect().await.expect("first connection");
        let second = other.connect().await.expect("second connection");
        let (first, second) = tokio::join!(
            first.read_dir(StoragePath::root()),
            second.read_dir(StoragePath::root()),
        );
        assert!(first.is_ok());
        assert!(second.is_ok());
        assert_eq!(
            runtime
                .requests()
                .iter()
                .filter(|request| request.method == "POST")
                .count(),
            1
        );
        runtime.push_json(200, serde_json::json!({
            "access_token": "unrelated-access", "refresh_token": "unrelated-refresh",
            "token_type": "Bearer", "expires_in": 3600
        }));
        independent
            .request_credentials(None)
            .await
            .expect("independent refresh");
        let authorization = other.authorization().expect("authorization");
        let update = authorization
            .credential_snapshot(0)
            .expect("refresh update");
        let generation = update.generation;
        let durable = repository
            .save_credentials(RecordCredentialUpdate {
                record: Arc::clone(record.record_id().expect("record ID")),
                update,
            })
            .await
            .expect("save newest credentials")
            .expect("advanced durable generation");
        assert_eq!(durable, generation);
        assert!(authorization.credential_snapshot(durable).is_none());
        assert_eq!(
            independent
                .credential_snapshot(0)
                .expect("independent update")
                .generation,
            generation
        );
        let saved: serde_json::Value = serde_json::from_slice(
            &std::fs::read(directory.path().join("drive.json"))
                .expect("saved config"),
        )
        .expect("json");
        assert_eq!(saved["storage"]["refresh_token"], "new-refresh");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn save_failure_retains_live_credentials_and_retry_needs_no_exchange()
    {
        let directory = tempfile::TempDir::new().expect("temporary directory");
        write_record(&directory);
        let repository = ConfigDir::new(directory.path().to_path_buf());
        let runtime = FakeOAuthRuntime::new(1000);
        runtime.push_json(
            200,
            serde_json::json!({
                "access_token": "new-access", "refresh_token": "new-refresh",
                "token_type": "Bearer", "expires_in": 3600
            }),
        );
        runtime.push_json(200, serde_json::json!({"value": []}));
        runtime.push_json(200, serde_json::json!({"value": []}));
        let connector = runtime
            .connector(
                provider_config(),
                directory
                    .path()
                    .join("drive.json")
                    .canonicalize()
                    .expect("path")
                    .to_string_lossy()
                    .into_owned(),
            )
            .expect("session");
        let record = repository
            .load_test_record(
                directory.path().join("drive.json"),
                Arc::new(connector),
            )
            .expect("load record with test connector");
        let owner = record.connector().expect("open connector");
        let record_id = record.record_id().expect("record ID");
        let authorization = owner.authorization().expect("authorization");
        let storage = owner.connect().await.expect("connection");
        std::fs::write(directory.path().join("drive.json"), "not json")
            .expect("break saving");
        let _ = storage
            .read_dir(StoragePath::root())
            .await
            .expect("refresh works");
        let snapshot = authorization
            .credential_snapshot(0)
            .expect("refresh update");
        let generation = snapshot.generation;
        assert!(
            repository
                .save_credentials(RecordCredentialUpdate {
                    record: Arc::clone(record_id),
                    update: snapshot,
                })
                .await
                .is_err()
        );
        let _ = storage
            .read_dir(StoragePath::root())
            .await
            .expect("live credentials still work");
        write_record(&directory);
        let snapshot = authorization
            .credential_snapshot(0)
            .expect("retained update");
        assert_eq!(snapshot.generation, generation);
        repository
            .save_credentials(RecordCredentialUpdate {
                record: Arc::clone(record_id),
                update: snapshot,
            })
            .await
            .expect("retry saves existing snapshot");
        let saved: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(directory.path().join("drive.json"))
                .expect("read config"),
        )
        .expect("json");
        assert_eq!(saved["storage"]["refresh_token"], "new-refresh");
        assert_eq!(saved["label"], "keep");
        assert_eq!(runtime.requests().len(), 3);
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
        let mounts = config_dir.list().collect::<Vec<_>>();
        let record = mounts.into_iter().next().expect("read config");
        assert_eq!(record.name, "demo");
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
        let mounts = config_dir.list().collect::<Vec<_>>();
        let record = mounts.into_iter().next().expect("read config");
        assert_eq!(record.name, "demo");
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
        let mounts = config_dir.list().collect::<Vec<_>>();
        let record = mounts.into_iter().next().expect("read config");
        assert_eq!(record.name, "demo");
        let record = config_dir.find("demo").expect("owned config");
        match record.connector().expect("open connector").connect().await {
            Ok(_) => panic!("should not connect"),
            Err(ConnectStorageError::Failed { message, .. }) => {
                assert_eq!(message, "yaml test");
            }
            Err(error) => panic!("unexpected connection error: {error}"),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn retains_a_host_session_for_a_named_onedrive_record() {
        let directory = TempDir::new().expect("temporary directory");
        let path = directory.path().join("drive.json");
        let original = r#"{
            "path": "/mnt/drive",
            "storage": {
                "type": "onedrive",
                "root": "/documents",
                "endpoint": "https://graph.microsoft.com/v1.0",
                "access_token": "opaque-access-only"
            }
        }"#;
        std::fs::write(&path, original).expect("write named record");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        let config = repository.find("drive").expect("load named record");
        let connector = config.connector().expect("open connector");
        let _first = connector.connect().await.expect("first connection");
        let _second = connector.connect().await.expect("second connection");
        let authorization = connector.authorization().expect("authorization");
        assert!(authorization.credential_snapshot(0).is_none());
        assert_eq!(
            std::fs::read_to_string(path).expect("read original"),
            original
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn loads_and_saves_a_non_onedrive_provider_without_host_dispatch() {
        let directory = TempDir::new().expect("temporary directory");
        let path = directory.path().join("fixture.json");
        let original = serde_json::json!({
            "path": "/mnt/fixture",
            "storage": {
                "type": "test", "bucket": "files", "username": "user",
                "password": "", "retired_code": "obsolete",
                "extension": {"arbitrary": [1, true]}
            }
        });
        std::fs::write(&path, original.to_string()).expect("write fixture");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        let record = repository.find("fixture").expect("load fixture");
        assert!(repository.find("fixture").is_err());
        let connector = Rc::clone(record.connector().expect("open connector"));
        assert!(matches!(
            connector.connect().await,
            Err(ConnectStorageError::NotAuthenticated { .. })
        ));

        let authorization = connector.authorization().expect("authorization");
        let device = authorization.device().expect("device authorization");
        assert!(authorization.redirect().is_none());
        let first = device.begin_device().await.expect("begin first sign-in");
        let attempt =
            device.begin_device().await.expect("begin sign-in").attempt;
        authorization.cancel(first.attempt);
        assert!(device.poll_device(first.attempt).await.is_err());
        device.poll_device(attempt).await.expect("finish sign-in");
        assert!(device.poll_device(attempt).await.is_err());

        assert!(connector.connect().await.is_ok());
        let snapshot =
            serde_json::to_value(record.config().mount.storage.as_ref())
                .expect("serialize saved config");
        assert_eq!(snapshot["password"], "");
        let update = authorization
            .credential_snapshot(0)
            .expect("credential update");
        assert!(!format!("{update:?}").contains("rotated-password"));
        let generation = update.generation;
        let id = record.record_id().expect("record ID");
        let other_path = directory.path().join("other.json");
        let other_original = original.to_string();
        std::fs::write(&other_path, &other_original)
            .expect("write second fixture");
        let other = ConfigDir::new(directory.path().to_path_buf());
        let _other_record = other.find("other").expect("open second fixture");
        assert_eq!(
            other
                .save_credentials(RecordCredentialUpdate {
                    record: Arc::clone(id),
                    update: authorization
                        .credential_snapshot(0)
                        .expect("credential update"),
                })
                .await,
            Err(SaveCredentialsError)
        );
        assert_eq!(
            std::fs::read_to_string(other_path).expect("second config"),
            other_original
        );
        let duplicate =
            authorization.credential_snapshot(0).expect("same update");
        let (first, second) = tokio::join!(
            repository.save_credentials(RecordCredentialUpdate {
                record: Arc::clone(id),
                update,
            }),
            repository.save_credentials(RecordCredentialUpdate {
                record: Arc::clone(id),
                update: duplicate,
            }),
        );
        let mut saved =
            [first.expect("first save"), second.expect("second save")];
        saved.sort_unstable();
        assert_eq!(saved, [None, Some(generation)]);
        let saved: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(path).expect("saved fixture"),
        )
        .expect("JSON file");
        assert_eq!(saved["storage"]["type"], "test");
        assert_eq!(saved["storage"]["password"], "rotated-password");
        assert_eq!(
            saved["storage"]["extension"],
            original["storage"]["extension"]
        );
        assert!(saved["storage"].get("retired_code").is_none());
        drop(record);
        assert!(matches!(
            repository.find("fixture"),
            Err(ConfigLookupError::Busy)
        ));
        drop(connector);
        let reloaded = repository.find("fixture").expect("load saved fixture");
        assert!(
            reloaded
                .connector()
                .expect("open connector")
                .connect()
                .await
                .is_ok()
        );
    }

    #[test]
    fn cancelled_save_keeps_record_locked_until_write_finishes() {
        let directory = TempDir::new().expect("temporary directory");
        let path = directory.path().join("fixture.json");
        std::fs::write(
            &path,
            r#"{"path":"/mnt/fixture","storage":{"type":"test","bucket":"files","username":"user","password":""}}"#,
        )
        .expect("write fixture");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        let competitor = ConfigDir::new(directory.path().to_path_buf());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            let record = repository.find("fixture").expect("own record");
            let authorization = record
                .connector()
                .expect("open connector")
                .authorization()
                .expect("authorization");
            let device = authorization.device().expect("device authorization");
            let attempt = device.begin_device().await.expect("begin sign-in");
            device.poll_device(attempt.attempt).await.expect("sign in");
            let id = record.record_id().expect("record ID");
            let active = repository.record(id).expect("active record");
            let _writer = active.saved.lock().expect("block writes");
            let update = authorization
                .credential_snapshot(0)
                .expect("sign-in update");
            let mut save =
                Box::pin(repository.save_credentials(RecordCredentialUpdate {
                    record: Arc::clone(id),
                    update,
                }));
            assert!(futures::poll!(&mut save).is_pending());
            drop(save);
            drop(record);

            assert!(matches!(
                competitor.find("fixture"),
                Err(ConfigLookupError::Busy)
            ));
        });

        // Tokio drains detached blocking jobs before the runtime drops.
        drop(runtime);
        let reopened = competitor.find("fixture").expect("record unlocked");
        let storage = serde_json::to_value(&reopened.config().mount.storage)
            .expect("saved storage config");
        assert_eq!(storage["password"], "rotated-password");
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
            .map(|record| record.name)
            .collect::<Vec<_>>();
        assert_eq!(names, ["alpha", "middle", "zebra"]);
    }

    #[test]
    fn ownership_survives_the_record_and_releases_with_its_identity() {
        let directory = TempDir::new().expect("temporary directory");
        std::fs::write(
            directory.path().join("drive.json"),
            r#"{"path":"/mnt/drive","storage":{"type":"empty"}}"#,
        )
        .expect("write config");
        let first = ConfigDir::new(directory.path().to_path_buf());
        let second = ConfigDir::new(directory.path().to_path_buf());
        let record = first.find("drive").expect("first owner");
        let id = Arc::clone(record.record_id().expect("record ID"));
        drop(record);

        assert!(matches!(second.find("drive"), Err(ConfigLookupError::Busy)));
        assert_eq!(second.list().count(), 1);
        drop(id);
        assert!(second.find("drive").is_ok());
    }

    #[test]
    fn invalid_provider_binding_has_a_redacted_diagnostic() {
        let directory = TempDir::new().expect("temporary directory");
        std::fs::write(
            directory.path().join("drive.json"),
            r#"{"path":"/mnt/drive","storage":{"type":"onedrive","endpoint":"https://sentinel-secret.example/v1.0"}}"#,
        )
        .expect("write config");
        let repository = ConfigDir::new(directory.path().to_path_buf());
        let error = repository.find("drive").expect_err("invalid binding");
        assert!(matches!(error, ConfigLookupError::Invalid));
        assert!(!format!("{error:?} {error}").contains("sentinel-secret"));
        assert!(matches!(
            repository.find("missing"),
            Err(ConfigLookupError::NotFound { .. })
        ));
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
            repository.list().map(|config| config.name).collect();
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
        assert_eq!(alias.metadata().name, "alias");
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
            .map(|record| record.name)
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

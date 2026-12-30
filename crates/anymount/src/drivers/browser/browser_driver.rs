#[path = "browser_driver_api.rs"]
mod browser_driver_api;
#[path = "workspace_write_session.rs"]
mod workspace_write_session;

pub use browser_driver_api::BrowserDriverApi;

use workspace_write_session::WorkspaceWriteSession;

use crate::domain::{
    ConnectMountError, DefaultDriverConfig, DirStream, DisconnectMountError,
    Driver, DriverConfig, Mount, MountConfig, MountError, ReadDirError,
    ReadFileAtError, StartWriteFileError, Storage, StorageAccessError,
    StoragePath, UnregisterMountError, WriteFileSession,
};
use async_trait::async_trait;
use futures::{StreamExt, io::AsyncWrite};
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize)]
/// Selects the browser workspace driver.
pub struct BrowserDriverConfig;

#[typetag::serde(name = "browser")]
impl DriverConfig for BrowserDriverConfig {
    fn init(&self) -> Box<dyn Driver> {
        Box::new(BrowserDriver::default())
    }
}

inventory::submit! {
    DefaultDriverConfig {
        priority: 0,
        config: &BrowserDriverConfig,
    }
}

/// Manages browser workspaces.
#[derive(Default)]
pub struct BrowserDriver {
    mounts: RefCell<HashMap<String, BrowserWorkspace>>,
}

#[derive(Clone)]
struct BrowserWorkspace {
    storage: Rc<dyn Storage>,
    connected: Rc<Cell<bool>>,
}

impl BrowserWorkspace {
    fn new(storage: Rc<dyn Storage>) -> Self {
        let connected = Rc::new(Cell::new(storage.access().is_none()));
        Self { storage, connected }
    }

    async fn connect(
        &self,
        request_permission: bool,
    ) -> Result<bool, StorageAccessError> {
        self.connected.set(false);
        let connected = match self.storage.access() {
            Some(access) => access.check(request_permission).await?,
            None => true,
        };
        self.connected.set(connected);
        Ok(connected)
    }

    fn disconnect(&self) {
        self.connected.set(false);
    }

    fn is_connected(&self) -> bool {
        self.connected.get()
    }
}

#[async_trait(?Send)]
impl Storage for BrowserWorkspace {
    async fn read_dir(
        &self,
        path: StoragePath,
    ) -> Result<DirStream, ReadDirError> {
        if !self.is_connected() {
            return Err(ReadDirError::Disconnected);
        }
        let result = self.storage.read_dir(path).await;
        if self.storage.access().is_none() {
            return result;
        }
        let entries = result.inspect_err(|error| {
            if matches!(error, ReadDirError::PermissionDenied) {
                self.disconnect();
            }
        })?;
        let connected = self.connected.clone();
        Ok(Box::pin(entries.map(move |entry| {
            if matches!(entry, Err(ReadDirError::PermissionDenied)) {
                connected.set(false);
            }
            entry
        })))
    }

    async fn read_file_at(
        &self,
        path: StoragePath,
        writer: &mut (dyn AsyncWrite + Unpin),
        range: std::ops::Range<u64>,
    ) -> Result<u64, ReadFileAtError> {
        if !self.is_connected() {
            return Err(ReadFileAtError::Disconnected);
        }
        self.storage
            .read_file_at(path, writer, range)
            .await
            .inspect_err(|error| {
                if matches!(error, ReadFileAtError::PermissionDenied)
                    && self.storage.access().is_some()
                {
                    self.disconnect();
                }
            })
    }

    async fn start_write_file(
        &self,
        path: StoragePath,
    ) -> Result<Box<dyn WriteFileSession + '_>, StartWriteFileError> {
        if !self.is_connected() {
            return Err(StartWriteFileError::Disconnected);
        }
        let session =
            self.storage.start_write_file(path).await.map_err(|error| {
                if matches!(error, StartWriteFileError::PermissionDenied) {
                    self.disconnect();
                }
                error
            })?;
        if !self.is_connected() {
            let mut session = session;
            let _ = session.abort().await;
            return Err(StartWriteFileError::Disconnected);
        }
        Ok(Box::new(WorkspaceWriteSession::new(
            session,
            self.connected.clone(),
        )))
    }
}

impl BrowserDriver {
    fn remove_mount(&self, name: &str) {
        let workspace = self.mounts.borrow_mut().remove(name);
        if let Some(workspace) = workspace {
            workspace.disconnect();
        }
    }

    fn register(&self, name: String, workspace: BrowserWorkspace) {
        self.mounts.borrow_mut().insert(name, workspace);
    }
}

impl std::fmt::Debug for BrowserDriver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserDriver").finish_non_exhaustive()
    }
}

#[async_trait(?Send)]
impl Driver for BrowserDriver {
    async fn mount(
        &self,
        mount: &MountConfig,
    ) -> Result<Box<dyn Mount>, MountError> {
        let connector = mount.storage.create_connector(mount.name.clone());
        let storage = connector.connect().await.map_err(|error| {
            MountError::CannotMountAtPath {
                path: mount.path.clone(),
                message: error.to_string(),
            }
        })?;
        let mount = BrowserMount::new(
            mount.name.clone(),
            mount.path.clone(),
            Rc::from(storage),
        );
        self.register(mount.name.clone(), mount.workspace.clone());
        Ok(Box::new(mount))
    }

    async fn unmount(&self, name: &str) -> Result<(), MountError> {
        self.remove_mount(name);
        Ok(())
    }
}

struct BrowserMount {
    name: String,
    path: PathBuf,
    workspace: BrowserWorkspace,
}

impl BrowserMount {
    fn new(name: String, path: PathBuf, storage: Rc<dyn Storage>) -> Self {
        Self {
            name,
            path,
            workspace: BrowserWorkspace::new(storage),
        }
    }

    async fn check_access(&self) -> Result<bool, ConnectMountError> {
        self.workspace
            .connect(false)
            .await
            .map_err(|error| ConnectMountError {
                path: self.path.clone(),
                message: error.to_string(),
            })
    }
}

#[async_trait(?Send)]
impl Mount for BrowserMount {
    fn name(&self) -> &str {
        &self.name
    }

    fn root(&self) -> &Path {
        &self.path
    }

    fn is_connected(&self) -> bool {
        self.workspace.is_connected()
    }

    async fn connect(&self) -> Result<(), ConnectMountError> {
        if self.check_access().await? {
            Ok(())
        } else {
            Err(ConnectMountError {
                path: self.path.clone(),
                message: "browser workspace permission is not granted"
                    .to_owned(),
            })
        }
    }

    async fn disconnect(&self) -> Result<(), DisconnectMountError> {
        self.workspace.disconnect();
        Ok(())
    }

    async fn unregister(&self) -> Result<(), UnregisterMountError> {
        self.disconnect()
            .await
            .map_err(|error| UnregisterMountError {
                path: self.path.clone(),
                message: error.message,
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{BrowserMount, BrowserWorkspace};
    use crate::domain::{
        Config, DirEntry, Mount, MountConfig, Storage, StorageConfig,
    };
    use crate::drivers::{
        adapters::JsStorageConnector,
        browser::{BrowserDriver, BrowserDriverConfig},
        init_driver,
    };
    use crate::test_utils::mocks::{FakeStorage, FakeWriter, TestDirEntry};
    use futures::io::AsyncWriteExt;
    use js_sys::{Function, Reflect};
    use std::{path::PathBuf, rc::Rc};
    use wasm_bindgen::JsValue;
    use wasm_bindgen_test::wasm_bindgen_test;

    fn workspace(storage: &FakeStorage) -> BrowserWorkspace {
        BrowserWorkspace::new(Rc::new(storage.clone()))
    }

    fn connector(storage: &FakeStorage) -> JsStorageConnector {
        JsStorageConnector::from_test_connector(Box::new(storage.clone()))
    }

    fn entry(name: &str, is_directory: bool) -> Box<dyn DirEntry> {
        Box::new(TestDirEntry {
            name: name.into(),
            is_directory,
            size: None,
            accessed: None,
        })
    }

    #[wasm_bindgen_test]
    fn browser_driver_is_the_default() {
        let driver = init_driver(None).expect("default driver is registered");
        assert_eq!(driver.kind(), std::any::type_name::<BrowserDriver>());
    }
    #[wasm_bindgen_test]
    fn shared_read_helpers_are_available() {
        let config: Box<dyn StorageConfig> = serde_json::from_str(
            r#"{"type":"local","path":"root:123e4567-e89b-42d3-a456-426614174000/folder"}"#,
        )
        .expect("local storage configuration is registered");
        let _ = config;
        let _read_file_at = crate::read_file_at::<dyn crate::Storage>;
    }

    #[wasm_bindgen_test]
    async fn registered_onedrive_can_prepare_redirect_and_mount() {
        let storage: Box<dyn StorageConfig> = serde_json::from_str(
            r#"{"type":"onedrive","client_id":"test-app","access_token":"test-token"}"#,
        )
        .expect("OneDrive is registered in Wasm");
        let connector = storage.create_connector("drive".into());
        let redirect = connector
            .authorization()
            .and_then(|authorization| authorization.redirect())
            .expect("OneDrive supports redirect authorization")
            .begin_redirect("https://app.example/callback")
            .await
            .expect("prepare redirect without network access");
        let url = url::Url::parse(&redirect.authorization_url)
            .expect("authorization URL");
        assert!(
            url.query_pairs()
                .any(|(key, value)| key == "code_challenge_method"
                    && value == "S256")
        );

        let config = Config {
            mount: MountConfig {
                name: "drive".into(),
                path: "drive".into(),
                storage,
            },
            driver: None,
        };
        let mount = crate::mount(&config).await.expect("mount OneDrive");
        assert!(mount.is_connected());
    }

    #[wasm_bindgen_test]
    async fn registered_gdrive_reads_and_writes_through_fetch() {
        use crate::domain::StoragePath;

        let restore = Function::new_no_args(r#"
            const previousFetch = globalThis.fetch;
            const previousWindow = globalThis.Window;
            globalThis.Window ??= class {
                static [Symbol.hasInstance](value) { return value === globalThis; }
            };
            globalThis.fetch = async (request, ...args) => {
                const url = new URL(request.url);
                if (url.origin !== 'https://www.googleapis.com') {
                    return previousFetch(request, ...args);
                }
                if (request.headers.get('Authorization') !== 'Bearer fixture') {
                    return new Response(null, {status: 401});
                }
                if (url.pathname === '/drive/v3/files'
                    && url.searchParams.get('q') === "'root' in parents and trashed = false and name = 'note'") {
                    return new Response('{"files":[{"id":"note-id","name":"note","mimeType":"text/plain"}]}');
                }
                if (url.pathname === '/drive/v3/files/note-id'
                    && url.searchParams.get('alt') === 'media'
                    && request.headers.get('Range') === 'bytes=1-2') {
                    return new Response('bc', {status: 206, headers: {'Content-Range': 'bytes 1-2/4'}});
                }
                if (url.pathname === '/upload/drive/v3/files/note-id'
                    && url.searchParams.get('uploadType') === 'media'
                    && request.method === 'PATCH' && await request.text() === 'new') {
                    return new Response('{}');
                }
                return new Response(null, {status: 404});
            };
            return () => {
                globalThis.fetch = previousFetch;
                if (previousWindow === undefined) delete globalThis.Window;
                else globalThis.Window = previousWindow;
            };
        "#).call0(&JsValue::UNDEFINED).expect("install Fetch fixture");
        let restore: Function = wasm_bindgen::JsCast::unchecked_into(restore);

        let result = async {
            let config: Box<dyn StorageConfig> = serde_json::from_str(
                r#"{"type":"gdrive","access_token":"fixture"}"#,
            )?;
            let storage =
                config.create_connector("drive".into()).connect().await?;
            let path = StoragePath::try_from(PathBuf::from("note"))?;
            let mut sink = Vec::new();
            let count =
                storage.read_file_at(path.clone(), &mut sink, 1..3).await?;
            let mut session = storage.start_write_file(path).await?;
            session.write_all(b"new").await?;
            session.finish().await?;
            Ok::<_, Box<dyn std::error::Error>>((count, sink))
        }
        .await;

        restore.call0(&JsValue::UNDEFINED).expect("restore Fetch");
        let (count, bytes) = result.expect("Drive operations through Fetch");
        assert_eq!(count, 2);
        assert_eq!(bytes, b"bc");
    }

    #[wasm_bindgen_test]
    async fn browser_mount_checks_root_access() {
        let storage = FakeStorage::default();
        storage.0.permission.set(Some(false));
        let mount = BrowserMount::new(
            "workspace".into(),
            "workspace".into(),
            Rc::new(storage.clone()),
        );
        assert_eq!(mount.name(), "workspace");
        assert!(!mount.is_connected());
        let error = mount.connect().await.expect_err("permission is pending");
        assert_eq!(
            error.message,
            "browser workspace permission is not granted"
        );
        storage.0.permission.set(None);
        let error = mount.connect().await.expect_err("permission denied");
        assert_eq!(error.message, "storage permission denied");
        assert!(!mount.is_connected());
        storage.0.permission.set(Some(true));
        mount.connect().await.expect("connect");
        assert!(mount.is_connected());
        mount.disconnect().await.expect("disconnect");
        assert!(!mount.is_connected());
    }

    #[wasm_bindgen_test]
    async fn browser_mount_propagates_connector_rejection_without_picker() {
        let rejecting: Box<dyn StorageConfig> = serde_json::from_str(
            r#"{"type":"cannot-connect","error_message":"connector rejected"}"#,
        )
        .expect("rejecting config");
        let tracker = js_sys::Object::new();
        Reflect::set(
            &tracker,
            &JsValue::from_str("calls"),
            &JsValue::from_f64(0.0),
        )
        .expect("initialize picker count");
        let picker = Function::new_with_args(
            "tracker",
            "return () => { tracker.calls++; throw new Error('unexpected picker'); }",
        )
        .call1(&JsValue::NULL, &tracker)
        .expect("create picker");
        let global = js_sys::global();
        Reflect::set(
            &global,
            &JsValue::from_str("showDirectoryPicker"),
            &picker,
        )
        .expect("install picker");
        let driver =
            init_driver(Some(&BrowserDriverConfig)).expect("configured driver");
        let result = driver
            .mount(&MountConfig {
                name: "workspace".into(),
                path: "workspace".into(),
                storage: rejecting,
            })
            .await;
        assert!(
            matches!(result, Err(error) if error.to_string().contains("connector rejected"))
        );
        assert_eq!(
            Reflect::get(&tracker, &JsValue::from_str("calls"))
                .expect("picker count")
                .as_f64(),
            Some(0.0)
        );
        Reflect::delete_property(
            &global,
            &JsValue::from_str("showDirectoryPicker"),
        )
        .expect("remove picker");
    }

    #[wasm_bindgen_test]
    async fn browser_driver_mounts_other_storage_configs() {
        use crate::test_utils::mocks::EmptyStorageConfig;

        let driver = init_driver(Some(&BrowserDriverConfig)).expect("driver");
        let mount = driver
            .mount(&MountConfig {
                name: "other".into(),
                path: "other".into(),
                storage: Box::new(EmptyStorageConfig),
            })
            .await
            .expect("mount");
        assert!(mount.is_connected());
        mount.disconnect().await.expect("disconnect");
        assert!(!mount.is_connected());
        mount.connect().await.expect("reconnect");
        assert!(mount.is_connected());
        let second = driver
            .mount(&MountConfig {
                name: "second".into(),
                path: "second".into(),
                storage: Box::new(EmptyStorageConfig),
            })
            .await
            .expect("reuse initialized driver for a second mount");
        driver.unmount("other").await.expect("unmount");
        assert!(second.is_connected());
        assert!(!mount.is_connected());
    }
    #[wasm_bindgen_test]
    async fn browser_storage_round_trips_bytes_and_reconnects() {
        use crate::domain::{ReadFileAtError, StoragePath};

        let fake = FakeStorage::default();
        fake.0.permission.set(Some(false));
        let storage = workspace(&fake);
        let path =
            StoragePath::try_from(PathBuf::from("note.bin")).expect("path");
        let mut writer = Vec::new();
        assert!(!storage.connect(false).await.expect("query"));
        assert!(matches!(
            storage
                .read_file_at(path.clone(), &mut writer, 0..65536)
                .await,
            Err(ReadFileAtError::Disconnected)
        ));
        assert!(storage.connect(true).await.expect("request"));
        assert!(matches!(
            storage
                .read_file_at(path.clone(), &mut writer, 0..65536)
                .await,
            Err(ReadFileAtError::NotFound)
        ));
        let mut session =
            storage.start_write_file(path.clone()).await.expect("start");
        session.write_all(&[0, 255, 42]).await.expect("write");
        session.finish().await.expect("finish");
        assert_eq!(
            storage
                .read_file_at(path.clone(), &mut writer, 1..2)
                .await
                .expect("bounded read"),
            1
        );
        assert_eq!(writer, [255]);
        writer.clear();
        assert_eq!(
            storage
                .read_file_at(path.clone(), &mut writer, 3..4)
                .await
                .expect("EOF"),
            0
        );
        assert_eq!(
            storage
                .read_file_at(path.clone(), &mut writer, 0..65537)
                .await
                .expect("read across chunks"),
            3
        );
        assert_eq!(writer, [0, 255, 42]);
        writer.clear();
        storage.disconnect();
        assert!(storage.connect(false).await.expect("reconnect"));
        assert_eq!(
            storage
                .read_file_at(path.clone(), &mut writer, 0..65536)
                .await
                .expect("read"),
            3
        );
        assert_eq!(writer, [0, 255, 42]);
        fake.0.read_denied.set(true);
        fake.0.permission.set(Some(false));
        assert!(matches!(
            storage
                .read_file_at(path.clone(), &mut writer, 0..65536)
                .await,
            Err(ReadFileAtError::PermissionDenied)
        ));
        assert!(!storage.is_connected());
        assert!(storage.connect(true).await.expect("request again"));
        fake.0.read_denied.set(false);
        writer.clear();
        assert_eq!(
            storage
                .read_file_at(path, &mut writer, 0..65536)
                .await
                .expect("read again"),
            3
        );
        assert_eq!(writer, [0, 255, 42]);
    }

    #[wasm_bindgen_test]
    async fn browser_ranges_await_partial_pending_sinks_at_current_position() {
        use crate::domain::StoragePath;

        let fake = FakeStorage::default();
        fake.0.source.set(Some(&[0, 1, 2, 3, 4, 5, 6]));
        let storage = workspace(&fake);
        storage.connect(false).await.expect("connect");
        let path = StoragePath::try_from(PathBuf::from("file")).expect("path");
        let mut writer = FakeWriter::new();
        writer.bytes.push(9);
        writer.max_write = 2;
        writer.pending = true;
        let count = storage
            .read_file_at(path, &mut writer, 2..6)
            .await
            .expect("range");
        assert_eq!(count, 4);
        assert_eq!(writer.bytes, [9, 2, 3, 4, 5]);
        assert_eq!(writer.pending_polls, 2);
        assert_eq!((writer.flushes, writer.closes), (0, 0));
    }

    #[wasm_bindgen_test]
    async fn browser_sink_errors_do_not_disconnect_or_finalize_the_sink() {
        use crate::domain::{ReadFileAtError, StoragePath};

        for zero in [false, true] {
            let fake = FakeStorage::default();
            fake.0.source.set(Some(&[0, 1, 2, 3, 4, 5, 6]));
            let storage = workspace(&fake);
            storage.connect(false).await.expect("connect");
            let path =
                StoragePath::try_from(PathBuf::from("file")).expect("path");
            let mut writer = FakeWriter::new();
            writer.pending = true;
            if zero {
                writer.zero_after = Some(2);
            } else {
                writer.fail_after = Some(2);
            }
            let error = storage
                .read_file_at(path, &mut writer, 1..6)
                .await
                .expect_err("sink must fail");
            let ReadFileAtError::Write(source) = error else {
                panic!("expected sink error, got {error:?}");
            };
            assert_eq!(
                source.kind(),
                if zero {
                    std::io::ErrorKind::WriteZero
                } else {
                    std::io::ErrorKind::PermissionDenied
                }
            );
            assert_eq!(writer.bytes, [1, 2]);
            assert_eq!((writer.flushes, writer.closes), (0, 0));
            assert!(storage.is_connected());
            assert_eq!(fake.0.reads.get(), 1);
        }
    }

    #[wasm_bindgen_test]
    async fn browser_ranges_stage_directly_into_sessions_until_caller_finishes()
    {
        use crate::domain::StoragePath;

        for abort in [false, true] {
            let fake = FakeStorage::default();
            fake.0.source.set(Some(&[0, 1, 2, 3, 4, 5, 6]));
            let storage = workspace(&fake);
            storage.connect(false).await.expect("connect");
            let path =
                StoragePath::try_from(PathBuf::from("file")).expect("path");
            let mut session =
                storage.start_write_file(path.clone()).await.expect("start");
            session.write_all(&[9]).await.expect("prefix");
            assert_eq!(
                storage
                    .read_file_at(path, session.as_mut(), 2..6)
                    .await
                    .expect("copy directly into session"),
                4
            );
            assert!(fake.0.writes.borrow().committed.is_none());
            assert!(!fake.0.writes.borrow().events.contains(&"abort"));
            session.write_all(&[8]).await.expect("sink stays open");
            if abort {
                session.abort().await.expect("caller abort");
                let state = fake.0.writes.borrow();
                assert!(state.committed.is_none());
                assert_eq!(
                    state
                        .events
                        .iter()
                        .filter(|&&event| event == "abort")
                        .count(),
                    1
                );
            } else {
                session.finish().await.expect("caller commit");
                assert_eq!(
                    fake.0.writes.borrow().committed.as_deref(),
                    Some(&[9, 2, 3, 4, 5, 8][..])
                );
            }
        }
    }

    #[wasm_bindgen_test]
    async fn browser_storage_lists_root_and_nested_directories() {
        use crate::domain::{DirStream, ReadDirError, StoragePath};
        use futures::{StreamExt, stream};

        let fake = FakeStorage::default();
        let path = StoragePath::try_from(PathBuf::from("notes")).expect("path");
        fake.0.directories.borrow_mut().extend([
            (
                StoragePath::root(),
                Box::pin(stream::iter([Ok(entry("notes", true))])) as DirStream,
            ),
            (
                path.clone(),
                Box::pin(stream::iter([Ok(entry("note.txt", false))])),
            ),
        ]);
        let storage = workspace(&fake);
        assert!(matches!(
            storage.read_dir(StoragePath::root()).await,
            Err(ReadDirError::Disconnected)
        ));
        assert!(storage.connect(false).await.expect("connect"));
        let mut root =
            storage.read_dir(StoragePath::root()).await.expect("root");
        let entry = root.next().await.expect("entry").expect("valid entry");
        assert_eq!(entry.file_name(), "notes");
        assert!(entry.is_dir());
        assert_eq!(entry.size(), None);
        assert_eq!(entry.accessed(), None);
        assert!(root.next().await.is_none());
        let mut nested = storage.read_dir(path).await.expect("nested");
        let entry = nested.next().await.expect("entry").expect("valid entry");
        assert_eq!(entry.file_name(), "note.txt");
        assert!(!entry.is_dir());
        assert_eq!(entry.size(), None);
        assert_eq!(entry.accessed(), None);
        assert!(nested.next().await.is_none());
        let missing =
            StoragePath::try_from(PathBuf::from("missing")).expect("path");
        assert!(matches!(
            storage.read_dir(missing).await,
            Err(ReadDirError::NotFound)
        ));
    }

    #[wasm_bindgen_test]
    async fn browser_keeps_remote_workspace_connected_after_item_denial() {
        use crate::domain::{ReadDirError, StoragePath};
        use crate::test_utils::mocks::{MockStorage, TestDirEntry};
        use futures::StreamExt;
        use std::path::Path;

        let mut storage = MockStorage::new();
        storage
            .expect_read_dir()
            .withf(|path| path.as_path() == Path::new("private"))
            .returning(|_| Err(ReadDirError::PermissionDenied));
        storage
            .expect_read_dir()
            .withf(|path| path.as_path() == Path::new("shared"))
            .returning(|_| {
                Ok(vec![Box::new(TestDirEntry {
                    name: "visible".into(),
                    is_directory: false,
                    size: None,
                    accessed: None,
                })])
            });
        let workspace = BrowserWorkspace::new(Rc::new(storage));
        let private = StoragePath::try_from(PathBuf::from("private"))
            .expect("private path");
        assert!(matches!(
            workspace.read_dir(private).await,
            Err(ReadDirError::PermissionDenied)
        ));
        let shared = StoragePath::try_from(PathBuf::from("shared"))
            .expect("shared path");
        let mut entries = workspace.read_dir(shared).await.expect("listing");
        let entry = entries.next().await.expect("entry").expect("visible");
        assert_eq!(entry.file_name(), "visible");
    }

    #[wasm_bindgen_test]
    async fn browser_directory_stream_is_lazy_and_reports_permission_errors() {
        use crate::domain::{ReadDirError, StoragePath};
        use futures::{StreamExt, stream};
        use std::{cell::Cell, task::Poll};

        let fake = FakeStorage::default();
        let calls = Rc::new(Cell::new(0));
        let observed = calls.clone();
        let stream = stream::poll_fn(move |_| {
            let item = match observed.get() {
                0 => Ok(entry("first", false)),
                1 => Err(ReadDirError::PermissionDenied),
                _ => return Poll::Ready(None),
            };
            observed.set(observed.get() + 1);
            Poll::Ready(Some(item))
        });
        fake.0
            .directories
            .borrow_mut()
            .insert(StoragePath::root(), Box::pin(stream));
        let storage = workspace(&fake);
        assert!(storage.connect(false).await.expect("connect"));
        let mut entries = storage
            .read_dir(StoragePath::root())
            .await
            .expect("listing");
        assert_eq!(calls.get(), 0);
        assert_eq!(
            entries
                .next()
                .await
                .expect("entry")
                .expect("valid entry")
                .file_name(),
            "first"
        );
        assert_eq!(calls.get(), 1);
        assert!(matches!(
            entries.next().await,
            Some(Err(ReadDirError::PermissionDenied))
        ));
        assert!(!storage.is_connected());
        assert!(entries.next().await.is_none());
        assert_eq!(calls.get(), 2);
    }

    #[wasm_bindgen_test]
    async fn browser_write_permission_failure_disconnects_storage() {
        use crate::domain::{StartWriteFileError, Storage, StoragePath};

        let fake = FakeStorage::default();
        let storage = workspace(&fake);
        fake.0
            .start_error
            .set(Some(StartWriteFileError::PermissionDenied));
        let path =
            StoragePath::try_from(PathBuf::from("note.bin")).expect("path");
        assert!(matches!(
            storage.start_write_file(path.clone()).await,
            Err(StartWriteFileError::Disconnected)
        ));
        assert!(storage.connect(false).await.expect("connect"));
        assert!(matches!(
            storage.start_write_file(path.clone()).await,
            Err(StartWriteFileError::PermissionDenied)
        ));
        assert!(!storage.is_connected());
        assert!(matches!(
            storage.start_write_file(path).await,
            Err(StartWriteFileError::Disconnected)
        ));
    }

    #[wasm_bindgen_test]
    async fn browser_api_restores_storage_with_a_new_driver() {
        use super::BrowserDriverApi;

        let storage = FakeStorage::default();
        let connector = connector(&storage);
        let first = BrowserDriverApi::new();
        first
            .mount_workspace("workspace".into(), "workspace".into(), &connector)
            .await
            .expect("mount");
        first
            .write_text(
                "workspace".into(),
                "note.txt".into(),
                "saved note".into(),
            )
            .await
            .expect("write");
        drop(first);
        storage.0.permission.set(Some(false));

        let restored = BrowserDriverApi::new();
        assert!(
            !restored
                .restore_workspace(
                    "workspace".into(),
                    "workspace".into(),
                    &connector,
                )
                .await
                .expect("restore")
        );
        assert!(!restored.is_connected("workspace".into()).expect("status"));
        assert!(
            restored
                .connect_workspace("workspace".into(), true)
                .await
                .expect("request permission")
        );
        assert_eq!(
            restored
                .read_text("workspace".into(), "note.txt".into())
                .await
                .expect("read"),
            "saved note"
        );
        restored
            .disconnect_workspace("workspace".into())
            .await
            .expect("disconnect");
        assert!(!restored.is_connected("workspace".into()).expect("status"));
        assert!(
            restored
                .read_text("workspace".into(), "note.txt".into())
                .await
                .is_err()
        );
        assert!(
            restored
                .connect_workspace("workspace".into(), false)
                .await
                .expect("reconnect")
        );
        assert_eq!(
            restored
                .read_text("workspace".into(), "note.txt".into())
                .await
                .expect("read after reconnect"),
            "saved note"
        );
        restored
            .unmount_workspace("workspace".into())
            .await
            .expect("unmount");
        assert!(restored.is_connected("workspace".into()).is_err());
    }

    #[wasm_bindgen_test]
    async fn failed_workspace_replacement_keeps_existing_storage() {
        use super::BrowserDriverApi;

        let original = FakeStorage::default();
        let driver = BrowserDriverApi::new();
        driver
            .mount_workspace(
                "workspace".into(),
                "workspace".into(),
                &connector(&original),
            )
            .await
            .expect("mount");
        driver
            .write_text(
                "workspace".into(),
                "note.txt".into(),
                "saved note".into(),
            )
            .await
            .expect("write");

        let pending = FakeStorage::default();
        pending.0.permission.set(Some(false));
        assert!(
            driver
                .mount_workspace(
                    "workspace".into(),
                    "workspace".into(),
                    &connector(&pending),
                )
                .await
                .is_err()
        );
        let broken = FakeStorage::default();
        broken.0.permission.set(None);
        assert!(
            driver
                .restore_workspace(
                    "workspace".into(),
                    "workspace".into(),
                    &connector(&broken),
                )
                .await
                .is_err()
        );
        assert!(driver.is_connected("workspace".into()).expect("connected"));
        assert_eq!(
            driver
                .read_text("workspace".into(), "note.txt".into())
                .await
                .expect("read"),
            "saved note"
        );
    }

    #[wasm_bindgen_test]
    async fn failed_browser_write_aborts_the_stream() {
        use crate::domain::{StoragePath, WriteFileError};

        let fake = FakeStorage::default();
        fake.0.writes.borrow_mut().finish_error =
            Some(WriteFileError::Failed {
                message: "close failed".into(),
            });
        let storage = workspace(&fake);
        assert!(storage.connect(false).await.expect("connect"));
        let path =
            StoragePath::try_from(PathBuf::from("note.bin")).expect("path");
        let mut session = storage.start_write_file(path).await.expect("start");
        session.write_all(&[1, 2]).await.expect("write");
        assert!(session.finish().await.is_err());
        session.abort().await.expect("abort failed write");
        let state = fake.0.writes.borrow();
        assert_eq!(
            state
                .events
                .iter()
                .filter(|&&event| event == "abort")
                .count(),
            1
        );
        assert!(state.committed.is_none());
    }
}

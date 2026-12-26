#[path = "browser_driver_api.rs"]
mod browser_driver_api;
#[path = "workspace_write_session.rs"]
mod workspace_write_session;

pub use browser_driver_api::BrowserDriverApi;

use workspace_write_session::WorkspaceWriteSession;

use crate::domain::{
    ConnectMountError, DisconnectMountError, Driver, DriverConfig, Mount,
    MountConfig, MountError, ReadDirError, ReadFileAtError,
    StartWriteFileError, Storage, StorageAccessError, StoragePath,
    UnregisterMountError, WriteFileSession,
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
    crate::domain::DefaultDriverConfig {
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
    ) -> Result<crate::domain::DirStream, ReadDirError> {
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
    use crate::domain::{
        Config, Mount, MountConfig, Storage, StorageConfig, StorageConnector,
    };
    use crate::drivers::{
        browser::{BrowserDriver, BrowserDriverConfig},
        init_driver,
    };
    use crate::storages::local::LocalStorage;
    use crate::test_utils::mocks::{FakeBrowserDirectoryHandle, FakeWriter};
    use futures::io::AsyncWriteExt;
    use js_sys::{Function, Reflect};
    use std::{path::PathBuf, rc::Rc};
    use wasm_bindgen::JsValue;
    use wasm_bindgen_test::wasm_bindgen_test;

    fn workspace(handle: JsValue) -> super::BrowserWorkspace {
        super::BrowserWorkspace::new(Rc::new(
            LocalStorage::from_directory_handle(handle),
        ))
    }

    #[wasm_bindgen_test]
    fn browser_driver_is_the_default() {
        let driver = init_driver(None).expect("default driver is registered");
        assert_eq!(driver.kind(), std::any::type_name::<BrowserDriver>());
    }
    #[wasm_bindgen_test]
    fn shared_read_helpers_are_available() {
        let config: Box<dyn StorageConfig> =
            serde_json::from_str(r#"{"type":"browser"}"#)
                .expect("browser storage configuration is registered");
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
    async fn shared_mount_uses_registered_browser_driver_and_storage_config() {
        let storage: Box<dyn StorageConfig> =
            serde_json::from_str(r#"{"type":"browser"}"#)
                .expect("browser storage configuration is registered");
        let global = js_sys::global();
        let handle = Function::new_no_args(
            r#"
            return {
                permission: 'prompt',
                picks: 0,
                async queryPermission() {
                    if (this.permission === 'denied') {
                        throw new DOMException('denied', 'NotAllowedError');
                    }
                    return this.permission;
                }
            };
            "#,
        )
        .call0(&JsValue::NULL)
        .expect("create handle");
        let picker = Function::new_with_args(
            "handle",
            "return () => { handle.picks++; return Promise.resolve(handle); }",
        )
        .call1(&JsValue::NULL, &handle)
        .expect("create picker");
        Reflect::set(
            &global,
            &JsValue::from_str("showDirectoryPicker"),
            &picker,
        )
        .expect("install directory picker");

        let config = Config {
            driver: None,
            mount: MountConfig {
                name: "workspace".to_owned(),
                path: PathBuf::from("workspace"),
                storage,
            },
        };
        let result = crate::mount(&config).await;
        assert!(matches!(
            result,
            Err(crate::MountError::CannotMount(
                crate::domain::MountError::CannotMountAtPath { path, message }
            )) if path == config.mount.path
                && message == "missing input for browser storage: directory handle"
        ));
        assert_eq!(
            Reflect::get(&handle, &JsValue::from_str("picks"))
                .expect("picker count")
                .as_f64(),
            Some(0.0)
        );
        Reflect::delete_property(
            &global,
            &JsValue::from_str("showDirectoryPicker"),
        )
        .expect("remove directory picker");

        let connector =
            LocalStorage::connector_from_directory_handle(handle.clone());
        let storage = connector.connect().await.expect("open saved handle");
        let mount = super::BrowserMount::new(
            config.mount.name,
            config.mount.path,
            Rc::from(storage),
        );
        assert_eq!(mount.name(), "workspace");
        assert!(!mount.is_connected());
        let set_permission = |permission| {
            Reflect::set(
                &handle,
                &JsValue::from_str("permission"),
                &JsValue::from_str(permission),
            )
            .expect("set permission");
        };
        let error = mount.connect().await.expect_err("permission is pending");
        assert_eq!(
            error.message,
            "browser workspace permission is not granted"
        );
        set_permission("denied");
        let error = mount.connect().await.expect_err("permission denied");
        assert_eq!(error.message, "storage permission denied");
        assert!(!mount.is_connected());
        set_permission("granted");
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
        let create_handle = Function::new_no_args(
            r#"
            let data;
            let permission = 'prompt';
            return {
                queryPermission: async () => permission,
                requestPermission: async () => { permission = 'granted'; return permission; },
                revoke: () => { permission = 'denied'; },
                getFileHandle: async (name, options) => {
                    if (permission !== 'granted') throw new DOMException('denied', 'NotAllowedError');
                    if (data === undefined && !options.create) throw new DOMException('missing', 'NotFoundError');
                    return {
                        getFile: async () => ({ slice: (start, end) => ({ arrayBuffer: async () => data.slice(start, end).buffer }) }),
                        createWritable: async () => ({
                            write: async bytes => { data = new Uint8Array(bytes); },
                            close: async () => {}, abort: async () => {}
                        })
                    };
                }
            };
        "#,
        );
        let handle =
            create_handle.call0(&JsValue::NULL).expect("create handle");
        let storage = workspace(handle.clone());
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
        assert!(
            storage
                .read_file_at(
                    path.clone(),
                    &mut writer,
                    9_007_199_254_740_991..9_007_199_254_740_992
                )
                .await
                .is_err()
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
        Function::new_with_args("handle", "handle.revoke()")
            .call1(&JsValue::NULL, &handle)
            .expect("revoke permission");
        assert!(matches!(
            storage
                .read_file_at(path.clone(), &mut writer, 0..65536)
                .await,
            Err(ReadFileAtError::PermissionDenied)
        ));
        assert!(!storage.is_connected());
        assert!(storage.connect(true).await.expect("request again"));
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

        let storage = workspace(FakeBrowserDirectoryHandle::default().into());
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
            let handle = JsValue::from(FakeBrowserDirectoryHandle::default());
            let storage = workspace(handle.clone());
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
            assert_eq!(
                Reflect::get(&handle, &JsValue::from_str("reads"))
                    .expect("read count")
                    .as_f64(),
                Some(1.0)
            );
        }
    }

    #[wasm_bindgen_test]
    async fn browser_ranges_stage_directly_into_sessions_until_caller_finishes()
    {
        use crate::domain::StoragePath;

        for abort in [false, true] {
            let handle = JsValue::from(FakeBrowserDirectoryHandle::default());
            let storage = workspace(handle.clone());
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
            for key in ["closes", "aborts"] {
                assert_eq!(
                    Reflect::get(&handle, &JsValue::from_str(key))
                        .expect("lifecycle count")
                        .as_f64(),
                    Some(0.0)
                );
            }
            assert!(
                Reflect::get(&handle, &JsValue::from_str("committed"))
                    .expect("commit state")
                    .is_null()
            );
            session.write_all(&[8]).await.expect("sink stays open");
            if abort {
                session.abort().await.expect("caller abort");
                assert!(
                    Reflect::get(&handle, &JsValue::from_str("committed"))
                        .expect("commit state")
                        .is_null()
                );
                assert_eq!(
                    Reflect::get(&handle, &JsValue::from_str("aborts"))
                        .expect("abort count")
                        .as_f64(),
                    Some(1.0)
                );
            } else {
                session.finish().await.expect("caller commit");
                let bytes =
                    Reflect::get(&handle, &JsValue::from_str("committed"))
                        .expect("committed bytes");
                assert_eq!(
                    js_sys::Uint8Array::new(&bytes).to_vec(),
                    [9, 2, 3, 4, 5, 8]
                );
            }
        }
    }

    #[wasm_bindgen_test]
    async fn browser_storage_lists_root_and_nested_directories() {
        use crate::domain::{ReadDirError, Storage, StoragePath};
        use futures::StreamExt;

        let handle = Function::new_no_args(
            r#"
            const listing = entries => ({
                values: () => {
                    let index = 0;
                    return { next: async () => index < entries.length
                        ? { value: entries[index++], done: false }
                        : { done: true } };
                }
            });
            const child = listing([{ name: 'note.txt', kind: 'file' }]);
            return Object.assign(listing([{ name: 'notes', kind: 'directory' }]), {
                queryPermission: async () => 'granted',
                getDirectoryHandle: async name => {
                    if (name === 'notes') return child;
                    throw new DOMException('missing', 'NotFoundError');
                }
            });
        "#,
        ).call0(&JsValue::NULL).expect("create handle");
        let storage = workspace(handle);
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
        let path = StoragePath::try_from(PathBuf::from("notes")).expect("path");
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
        use super::BrowserWorkspace;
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
        use crate::domain::{ReadDirError, Storage, StoragePath};
        use futures::StreamExt;

        let handle = Function::new_no_args(
            r#"
            const handle = { calls: 0, queryPermission: async () => 'granted' };
            handle.values = () => ({ next: async () => {
                handle.calls++;
                if (handle.calls === 1) return { value: { name: 'first', kind: 'file' }, done: false };
                throw new DOMException('denied', 'NotAllowedError');
            }});
            return handle;
            "#,
        ).call0(&JsValue::NULL).expect("create handle");
        let storage = workspace(handle.clone());
        assert!(storage.connect(false).await.expect("connect"));
        let mut entries = storage
            .read_dir(StoragePath::root())
            .await
            .expect("listing");
        let calls = || {
            Reflect::get(&handle, &JsValue::from_str("calls"))
                .expect("calls")
                .as_f64()
        };
        assert_eq!(calls(), Some(0.0));
        assert_eq!(
            entries
                .next()
                .await
                .expect("entry")
                .expect("valid entry")
                .file_name(),
            "first"
        );
        assert_eq!(calls(), Some(1.0));
        assert!(matches!(
            entries.next().await,
            Some(Err(ReadDirError::PermissionDenied))
        ));
        assert!(!storage.is_connected());
        assert!(entries.next().await.is_none());
        assert_eq!(calls(), Some(2.0));
    }

    #[wasm_bindgen_test]
    async fn browser_write_permission_failure_disconnects_storage() {
        use crate::domain::{StartWriteFileError, Storage, StoragePath};

        let handle = Function::new_no_args(
            "return { queryPermission: async () => 'granted', getFileHandle: async () => { throw new DOMException('denied', 'NotAllowedError'); } }",
        ).call0(&JsValue::NULL).expect("create handle");
        let storage = workspace(handle);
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
    async fn browser_api_restores_saved_handle_with_a_new_driver() {
        use super::BrowserDriverApi;
        let handle = Function::new_no_args(
            r#"
            let data = new Uint8Array();
            return {
                permission: 'granted',
                async queryPermission() { return this.permission; },
                async requestPermission() {
                    this.permission = 'granted';
                    return this.permission;
                },
                getFileHandle: async () => ({
                    getFile: async () => ({ slice: (start, end) => ({ arrayBuffer: async () => data.slice(start, end).buffer }) }),
                    createWritable: async () => ({
                        write: async value => { data = new Uint8Array(value); },
                        close: async () => {}, abort: async () => {}
                    })
                })
            };
        "#,
        )
        .call0(&JsValue::NULL)
        .expect("create handle");
        let picker = Function::new_with_args(
            "handle",
            "return () => Promise.resolve(handle)",
        )
        .call1(&JsValue::NULL, &handle)
        .expect("create picker");
        let global = js_sys::global();
        Reflect::set(
            &global,
            &JsValue::from_str("showDirectoryPicker"),
            &picker,
        )
        .expect("install picker");
        let first = BrowserDriverApi::new();
        first
            .mount_workspace("workspace".into(), "workspace".into())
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
        let saved = first.directory_handle("workspace".into()).expect("handle");
        assert_eq!(saved, handle);
        Reflect::set(
            &handle,
            &JsValue::from_str("permission"),
            &JsValue::from_str("prompt"),
        )
        .expect("clear permission");

        let restored = BrowserDriverApi::new();
        assert!(
            !restored
                .restore_workspace(
                    "workspace".into(),
                    "workspace".into(),
                    saved.clone()
                )
                .await
                .expect("restore")
        );
        assert!(!restored.is_connected("workspace".into()).expect("status"));
        assert_eq!(
            restored
                .directory_handle("workspace".into())
                .expect("handle"),
            saved
        );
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
        assert_eq!(
            restored
                .directory_handle("workspace".into())
                .expect("handle"),
            saved
        );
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
        assert!(restored.directory_handle("workspace".into()).is_err());
        Reflect::delete_property(
            &global,
            &JsValue::from_str("showDirectoryPicker"),
        )
        .expect("remove picker");
    }

    #[wasm_bindgen_test]
    async fn failed_workspace_replacement_keeps_existing_storage() {
        use super::BrowserDriverApi;

        let picker = Function::new_no_args(
            r#"
            let data = new Uint8Array();
            let selected = 0;
            const first = {
                queryPermission: async () => 'granted',
                getFileHandle: async () => ({
                    getFile: async () => ({ slice: (start, end) => ({ arrayBuffer: async () => data.slice(start, end).buffer }) }),
                    createWritable: async () => ({
                        write: async value => { data = new Uint8Array(value); },
                        close: async () => {}, abort: async () => {}
                    })
                })
            };
            const second = { queryPermission: async () => 'prompt' };
            return async ({ mode }) => {
                if (mode !== 'readwrite') throw new Error('expected writable picker');
                if (selected === 2) throw new DOMException('picker canceled', 'AbortError');
                return selected++ === 0 ? first : second;
            };
        "#,
        ).call0(&JsValue::NULL).expect("create picker");
        let global = js_sys::global();
        Reflect::set(
            &global,
            &JsValue::from_str("showDirectoryPicker"),
            &picker,
        )
        .expect("install picker");
        let driver = BrowserDriverApi::new();
        driver
            .mount_workspace("workspace".into(), "workspace".into())
            .await
            .expect("mount");
        let original =
            driver.directory_handle("workspace".into()).expect("handle");
        driver
            .write_text(
                "workspace".into(),
                "note.txt".into(),
                "saved note".into(),
            )
            .await
            .expect("write");

        assert!(
            driver
                .mount_workspace("workspace".into(), "workspace".into())
                .await
                .is_err()
        );
        let canceled = driver
            .mount_workspace("workspace".into(), "workspace".into())
            .await
            .expect_err("picker canceled");
        assert_eq!(
            canceled.as_string().as_deref(),
            Some(
                "failed to mount at workspace: failed to connect browser storage: picker canceled"
            )
        );
        let broken = Function::new_no_args("return { queryPermission: async () => { throw new Error('unavailable'); } }")
            .call0(&JsValue::NULL).expect("create broken handle");
        assert!(
            driver
                .restore_workspace(
                    "workspace".into(),
                    "workspace".into(),
                    broken
                )
                .await
                .is_err()
        );
        assert_eq!(
            driver.directory_handle("workspace".into()).expect("handle"),
            original
        );
        assert!(driver.is_connected("workspace".into()).expect("connected"));
        assert_eq!(
            driver
                .read_text("workspace".into(), "note.txt".into())
                .await
                .expect("read"),
            "saved note"
        );
        Reflect::delete_property(
            &global,
            &JsValue::from_str("showDirectoryPicker"),
        )
        .expect("remove picker");
    }

    #[wasm_bindgen_test]
    async fn failed_browser_write_aborts_the_stream() {
        use crate::domain::{Storage, StoragePath};

        let handle = Function::new_no_args(
            r#"
            let handle = { aborts: 0 };
            handle.queryPermission = async () => 'granted';
            handle.getFileHandle = async () => ({
                createWritable: async () => ({
                    write: async () => {},
                    close: async () => { throw new Error('close failed'); },
                    abort: async () => { handle.aborts += 1; }
                })
            });
            return handle;
        "#,
        )
        .call0(&JsValue::NULL)
        .expect("create handle");
        let storage = workspace(handle.clone());
        assert!(storage.connect(false).await.expect("connect"));
        let path =
            StoragePath::try_from(PathBuf::from("note.bin")).expect("path");
        let mut session = storage.start_write_file(path).await.expect("start");
        session.write_all(&[1, 2]).await.expect("write");
        assert!(session.finish().await.is_err());
        session.abort().await.expect("abort failed write");
        assert_eq!(
            Reflect::get(&handle, &JsValue::from_str("aborts"))
                .expect("abort count")
                .as_f64(),
            Some(1.0)
        );
    }
}

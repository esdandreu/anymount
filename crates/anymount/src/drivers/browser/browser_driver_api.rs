use super::{BrowserDriver, BrowserMount, BrowserWorkspace};
use crate::domain::{
    AuthorizationError, MAX_READ_FILE_AT_RANGE_SIZE, ReadFileAtError,
    StartWriteFileError, Storage, StorageAccessError, StoragePath,
    WriteFileError,
};
use crate::drivers::adapters::JsStorageConnector;
use futures::io::AsyncWriteExt;
use std::path::PathBuf;
use std::rc::Rc;
use wasm_bindgen::{JsValue, prelude::wasm_bindgen};

#[wasm_bindgen]
/// Exposes the browser driver to a static JavaScript application.
pub struct BrowserDriverApi {
    driver: BrowserDriver,
}

#[wasm_bindgen]
impl BrowserDriverApi {
    /// Creates a browser driver instance.
    #[wasm_bindgen(constructor)]
    pub fn new() -> Self {
        Self {
            driver: BrowserDriver::default(),
        }
    }

    /// Opens a connector and mounts its storage as a workspace.
    ///
    /// # Errors
    ///
    /// Returns an error if the connector cannot open or access is not granted.
    pub async fn mount_workspace(
        &self,
        name: String,
        path: String,
        connector: &JsStorageConnector,
    ) -> Result<(), JsValue> {
        let mount = Self::open_workspace(name, path, connector).await?;
        if !mount
            .workspace
            .connect(false)
            .await
            .map_err(connect_js_error)?
        {
            return Err(connect_js_error(StorageAccessError::PermissionDenied));
        }
        self.driver.register(mount.name, mount.workspace);
        Ok(())
    }

    /// Opens a connector and restores its workspace without prompting.
    ///
    /// # Errors
    ///
    /// Returns an error if the connector cannot open or access cannot be checked.
    pub async fn restore_workspace(
        &self,
        name: String,
        path: String,
        connector: &JsStorageConnector,
    ) -> Result<bool, JsValue> {
        let mount = Self::open_workspace(name, path, connector).await?;
        let connected = mount
            .workspace
            .connect(false)
            .await
            .map_err(connect_js_error)?;
        self.driver.register(mount.name, mount.workspace);
        Ok(connected)
    }

    /// Connects a saved workspace and optionally requests permission.
    ///
    /// # Errors
    ///
    /// Returns an error if the workspace is not mounted or access fails.
    pub async fn connect_workspace(
        &self,
        name: String,
        request_permission: bool,
    ) -> Result<bool, JsValue> {
        let workspace = self.workspace(&name)?;
        workspace
            .connect(request_permission)
            .await
            .map_err(connect_js_error)
    }

    /// Disconnects a workspace without unregistering its storage.
    ///
    /// # Errors
    ///
    /// Returns an error if the workspace is not mounted or disconnect fails.
    pub async fn disconnect_workspace(
        &self,
        name: String,
    ) -> Result<(), JsValue> {
        self.workspace(&name)?.disconnect();
        Ok(())
    }

    /// Unregisters a browser workspace.
    pub async fn unmount_workspace(&self, name: String) -> Result<(), JsValue> {
        self.driver.remove_mount(&name);
        Ok(())
    }
    /// Reads UTF-8 text from a file in the connected workspace.
    ///
    /// # Errors
    ///
    /// Returns an error if the workspace is disconnected or the file cannot be read.
    pub async fn read_text(
        &self,
        name: String,
        file_name: String,
    ) -> Result<String, JsValue> {
        let path = StoragePath::try_from(PathBuf::from(file_name)).map_err(
            |error| js_error(&error.to_string(), Some("InvalidPathError")),
        )?;
        let storage = self.workspace(&name)?;
        let mut writer = Vec::new();
        let mut offset = 0;
        let size = MAX_READ_FILE_AT_RANGE_SIZE as u64;
        loop {
            let count = storage
                .read_file_at(path.clone(), &mut writer, offset..offset + size)
                .await
                .map_err(read_js_error)?;
            offset += count;
            if count < size {
                break;
            }
        }
        String::from_utf8(writer)
            .map_err(|error| js_error(&error.to_string(), None))
    }

    /// Writes UTF-8 text to a file in the connected workspace.
    ///
    /// # Errors
    ///
    /// Returns an error if the workspace is disconnected or the file cannot be written.
    pub async fn write_text(
        &self,
        name: String,
        file_name: String,
        value: String,
    ) -> Result<(), JsValue> {
        let path = StoragePath::try_from(PathBuf::from(file_name)).map_err(
            |error| js_error(&error.to_string(), Some("InvalidPathError")),
        )?;
        let workspace = self.workspace(&name)?;
        let mut session = workspace
            .start_write_file(path)
            .await
            .map_err(start_write_file_js_error)?;
        let result = async {
            session
                .write_all(value.as_bytes())
                .await
                .map_err(WriteFileError::from)?;
            session.finish().await
        }
        .await;
        if result.is_err() {
            let _ = session.abort().await;
        }
        result.map_err(write_js_error)
    }

    /// Reports whether a browser workspace is connected.
    ///
    /// # Errors
    ///
    /// Returns an error if the workspace is not mounted.
    pub fn is_connected(&self, name: String) -> Result<bool, JsValue> {
        Ok(self.workspace(&name)?.is_connected())
    }
}

impl BrowserDriverApi {
    async fn open_workspace(
        name: String,
        path: String,
        connector: &JsStorageConnector,
    ) -> Result<BrowserMount, JsValue> {
        let storage = connector.connect().await?;
        Ok(BrowserMount::new(
            name,
            PathBuf::from(path),
            Rc::from(storage),
        ))
    }

    fn workspace(&self, name: &str) -> Result<BrowserWorkspace, JsValue> {
        self.driver
            .mounts
            .borrow()
            .get(name)
            .cloned()
            .ok_or_else(|| {
                js_error(
                    "browser workspace is not mounted",
                    Some("DisconnectedError"),
                )
            })
    }
}

fn connect_js_error(error: StorageAccessError) -> JsValue {
    let name = match error {
        StorageAccessError::PermissionDenied => Some("NotAllowedError"),
        _ => None,
    };
    js_error(&error.to_string(), name)
}

fn read_js_error(error: ReadFileAtError) -> JsValue {
    let name = match error {
        ReadFileAtError::NotFound => Some("NotFoundError"),
        ReadFileAtError::PermissionDenied => Some("NotAllowedError"),
        ReadFileAtError::Disconnected => Some("DisconnectedError"),
        ReadFileAtError::Authorization(AuthorizationError::SignInRequired) => {
            Some("SignInRequiredError")
        }
        _ => None,
    };
    js_error(&error.to_string(), name)
}

fn start_write_file_js_error(error: StartWriteFileError) -> JsValue {
    let name = match error {
        StartWriteFileError::NotFound => Some("NotFoundError"),
        StartWriteFileError::PermissionDenied
        | StartWriteFileError::ReadOnly => Some("NotAllowedError"),
        StartWriteFileError::Disconnected => Some("DisconnectedError"),
        _ => None,
    };
    js_error(&error.to_string(), name)
}

fn write_js_error(error: WriteFileError) -> JsValue {
    let name = match error {
        WriteFileError::NotFound => Some("NotFoundError"),
        WriteFileError::PermissionDenied => Some("NotAllowedError"),
        WriteFileError::Disconnected => Some("DisconnectedError"),
        WriteFileError::Authorization(AuthorizationError::SignInRequired) => {
            Some("SignInRequiredError")
        }
        _ => None,
    };
    js_error(&error.to_string(), name)
}

fn js_error(message: &str, name: Option<&str>) -> JsValue {
    let result = js_sys::Error::new(message);
    if let Some(name) = name {
        result.set_name(name);
    }
    result.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::AccessMode;
    use crate::drivers::adapters::JsFolderPicker;
    use crate::test_utils::{
        mock_directory_handle_store,
        mocks::{
            FakeBrowserDirectoryHandle, FakeRedirectConnector, FakeStorage,
        },
    };
    use js_sys::{Array, Function, Reflect};
    use wasm_bindgen::JsCast;
    use wasm_bindgen_test::wasm_bindgen_test;

    #[wasm_bindgen_test]
    async fn saved_handle_queries_without_prompting_until_requested() {
        let storage = FakeStorage::default();
        storage.0.permission.set(Some(false));
        let connector = JsStorageConnector::from_test_connector(
            Box::new(storage.clone()),
            AccessMode::ReadWrite,
        );
        let api = BrowserDriverApi::new();
        let name = "workspace".to_owned();

        assert!(
            !api.restore_workspace(name.clone(), name.clone(), &connector)
                .await
                .expect("restore ungranted storage")
        );
        assert!(
            !api.connect_workspace(name.clone(), false)
                .await
                .expect("query without prompting")
        );
        assert!(!api.is_connected(name.clone()).expect("disconnected"));
        assert_eq!(storage.0.permission_requests.get(), 0);

        assert!(
            api.connect_workspace(name.clone(), true)
                .await
                .expect("request permission")
        );
        assert!(api.is_connected(name).expect("connected"));
        assert_eq!(storage.0.permission_requests.get(), 1);
    }

    fn error_name(error: JsValue) -> String {
        error.unchecked_into::<js_sys::Error>().name().into()
    }

    #[wasm_bindgen_test]
    async fn redirect_survives_reload_and_mounts_the_signed_in_storage() {
        let fixture: Array = Function::new_no_args(
            r#"
            const keys = ['location', 'sessionStorage', 'history'];
            const saved = keys.map(key => Object.getOwnPropertyDescriptor(globalThis, key));
            const records = new Map();
            const location = { href: 'https://app.example/' };
            const sessionStorage = {
                getItem(key) { return records.get(key) ?? null; },
                setItem(key, value) {
                    if (this.failWrites) throw new Error('test storage denied');
                    records.set(key, value);
                },
                removeItem(key) { records.delete(key); }
            };
            const history = {
                state: null,
                replaceState(_state, _title, url) {
                    if (this.failReplace) throw new Error('test history denied');
                    location.href = url;
                }
            };
            Object.defineProperties(globalThis, Object.fromEntries(
                [location, sessionStorage, history].map((value, i) =>
                    [keys[i], { configurable: true, value }])
            ));
            const restore = () => keys.forEach((key, i) => {
                if (saved[i]) Object.defineProperty(globalThis, key, saved[i]);
                else delete globalThis[key];
            });
            return [location, sessionStorage, history, restore];
            "#,
        )
        .call0(&JsValue::UNDEFINED)
        .expect("install browser globals")
        .unchecked_into();
        let location = fixture.get(0);
        let session_storage = fixture.get(1);
        let history = fixture.get(2);
        let restore: Function = fixture.get(3).unchecked_into();

        let set = |target: &JsValue, key: &str, value: &JsValue| {
            assert!(
                Reflect::set(target, &key.into(), value)
                    .expect("set browser mock")
            );
        };
        let navigate = |url: &str| set(&location, "href", &url.into());
        let provider = FakeRedirectConnector::default();
        let fresh = || {
            JsStorageConnector::from_test_connector(
                Box::new(provider.new_session()),
                AccessMode::ReadWrite,
            )
        };
        let page = fresh();
        let api = BrowserDriverApi::new();
        let mount = async |connector: &JsStorageConnector| {
            api.mount_workspace(
                "workspace".into(),
                "workspace".into(),
                connector,
            )
            .await
        };
        let redirect = "https://app.example/callback";
        assert_eq!(
            error_name(mount(&page).await.expect_err("sign-in required")),
            "SignInRequiredError"
        );
        assert_eq!(
            error_name(
                page.begin_redirect("https://other.example/callback")
                    .await
                    .expect_err("wrong origin")
            ),
            "SetupError"
        );
        set(&session_storage, "failWrites", &true.into());
        assert_eq!(
            error_name(
                page.begin_redirect(redirect)
                    .await
                    .expect_err("continuation must be saved")
            ),
            "ContinuationStorageError"
        );
        set(&session_storage, "failWrites", &false.into());

        let failed =
            page.begin_redirect(redirect).await.expect("begin redirect");
        set(&history, "failReplace", &true.into());
        navigate(&failed);
        assert_eq!(
            error_name(
                page.complete_redirect()
                    .await
                    .expect_err("history cleanup failed")
            ),
            "SetupError"
        );
        assert_eq!(
            error_name(
                mount(&page)
                    .await
                    .expect_err("cleanup failed before signing in")
            ),
            "SignInRequiredError"
        );
        assert_eq!(
            error_name(
                fresh()
                    .complete_redirect()
                    .await
                    .expect_err("failed callback was consumed")
            ),
            "InvalidCallbackError"
        );
        set(&history, "failReplace", &false.into());
        navigate(redirect);

        let stale = page
            .begin_redirect(redirect)
            .await
            .expect("begin first redirect");
        let current = page
            .begin_redirect(redirect)
            .await
            .expect("replace first redirect");
        drop(page);

        let page = fresh();
        navigate(&stale);
        assert_eq!(
            error_name(
                page.complete_redirect().await.expect_err("stale callback")
            ),
            "InvalidCallbackError"
        );
        navigate(&current);
        page.complete_redirect()
            .await
            .expect("resume sign-in after reload");
        assert_eq!(
            Reflect::get(&location, &"href".into())
                .expect("callback location")
                .as_string()
                .as_deref(),
            Some(redirect)
        );
        assert_eq!(
            error_name(
                page.begin_redirect(redirect)
                    .await
                    .expect_err("credentials have changed")
            ),
            "SetupError"
        );
        navigate(&current);
        assert_eq!(
            error_name(
                fresh()
                    .complete_redirect()
                    .await
                    .expect_err("callback cannot be reused")
            ),
            "InvalidCallbackError"
        );

        mount(&page).await.expect("mount signed-in storage");
        api.write_text(
            "workspace".into(),
            "note.txt".into(),
            "signed in".into(),
        )
        .await
        .expect("write through signed-in connector");
        assert_eq!(
            api.read_text("workspace".into(), "note.txt".into())
                .await
                .expect("read written note"),
            "signed in"
        );

        for mode in [AccessMode::Read, AccessMode::ReadWrite] {
            let connector = JsStorageConnector::from_test_connector(
                Box::new(provider.new_session()),
                mode,
            );
            connector
                .begin_redirect(redirect)
                .await
                .expect("begin provider consent");
            assert_eq!(provider.requested_mode(), Some(mode));
        }

        restore
            .call0(&JsValue::UNDEFINED)
            .expect("restore browser globals");
    }

    #[wasm_bindgen_test]
    async fn read_only_workspace_rejects_writes_without_disconnecting() {
        let connector = JsStorageConnector::new(
            r#"{"type":"test-memory","note":"original"}"#,
            "read-only".into(),
            "read",
        )
        .expect("writable provider with read-only mount policy");
        let driver = BrowserDriverApi::new();
        let name = || "read-only".to_owned();
        let file = || "anymount-note.txt".to_owned();
        driver
            .mount_workspace(name(), name(), &connector)
            .await
            .expect("mount");
        assert_eq!(
            error_name(
                driver
                    .write_text(name(), file(), "altered".into())
                    .await
                    .expect_err("read-only mount")
            ),
            "NotAllowedError"
        );
        assert_eq!(
            driver
                .read_text(name(), file())
                .await
                .expect("still connected"),
            "original"
        );
    }

    #[wasm_bindgen_test]
    async fn folder_selection_returns_requested_access_mode() {
        let (restore, handles) = mock_directory_handle_store();
        let root: JsValue = FakeBrowserDirectoryHandle::default().into();
        Reflect::set(
            &root,
            &"getDirectoryHandle".into(),
            &Function::new_no_args("return Promise.resolve(this);").into(),
        )
        .expect("expose child directory");
        handles.set(&"/workspace".into(), &root);
        let config = r#"{"type":"local","path":"/workspace/root"}"#;
        let picker =
            JsFolderPicker::new(config, "workspace".into(), "read_write")
                .expect("folder picker");
        for mode in ["read", "read_write"] {
            let result =
                picker.select("child", mode).await.expect("select folder");
            let selection: serde_json::Value =
                serde_json::from_str(&result).expect("selection JSON");
            assert_eq!(selection["access_mode"], mode);
            assert_eq!(selection["config"]["directory"], "child");
            assert!(selection["config"].get("access_mode").is_none());
        }
        let picker = JsFolderPicker::new(config, "workspace".into(), "read")
            .expect("read-only folder picker");
        assert_eq!(
            error_name(
                picker
                    .select("child", "read_write")
                    .await
                    .expect_err("cannot widen access")
            ),
            "PermissionDeniedError"
        );
        assert_eq!(
            error_name(
                picker
                    .select("child", "write")
                    .await
                    .expect_err("invalid mode")
            ),
            "SetupError"
        );
        restore
            .call0(&JsValue::UNDEFINED)
            .expect("restore IndexedDB");
    }

    #[wasm_bindgen_test]
    fn rejects_invalid_browser_access_modes() {
        let config = r#"{"type":"local","path":"/workspace"}"#;
        for invalid in ["", "write"] {
            assert_eq!(
                error_name(
                    JsStorageConnector::new(
                        config,
                        "workspace".into(),
                        invalid
                    )
                    .expect_err("invalid connector mode")
                ),
                "SetupError"
            );
            assert_eq!(
                error_name(
                    JsFolderPicker::new(config, "workspace".into(), invalid)
                        .expect_err("invalid picker mode")
                ),
                "SetupError"
            );
        }
    }

    #[wasm_bindgen_test]
    async fn discovered_provider_opens_and_saves_without_browser_specific_setup()
     {
        let catalog = js_sys::JSON::stringify(
            &JsStorageConnector::storage_kinds().expect("get storage kinds"),
        )
        .expect("encode catalog");
        let catalog: Vec<serde_json::Value> =
            serde_json::from_str(&String::from(catalog))
                .expect("storage catalog");
        let kind = catalog
            .iter()
            .find(|row| row["kind"] == "test-memory")
            .expect("discover test provider");
        assert_eq!(
            kind["fields"],
            serde_json::json!([{
                "type": "text",
                "key": "note",
                "label": "Initial note",
                "required": true
            }])
        );
        let mut config = serde_json::Map::new();
        config.insert("type".into(), kind["kind"].clone());
        config.insert(
            kind["fields"][0]["key"].as_str().expect("field").into(),
            "seed note".into(),
        );
        let config = serde_json::Value::Object(config).to_string();
        for identity in [String::new(), "a".repeat(257)] {
            assert_eq!(
                error_name(
                    JsStorageConnector::new(&config, identity, "read_write")
                        .expect_err("invalid identity")
                ),
                "SetupError"
            );
        }
        assert_eq!(
            error_name(
                JsFolderPicker::new(&config, "third".into(), "read_write")
                    .expect_err("provider does not support folder picking")
            ),
            "NotSupportedError"
        );
        let connector =
            JsStorageConnector::new(&config, "third".into(), "read_write")
                .expect("construct discovered connector");
        assert_eq!(
            error_name(
                connector
                    .begin_redirect("https://app.example/callback")
                    .await
                    .expect_err("connector does not support redirect")
            ),
            "NotSupportedError"
        );
        let driver = BrowserDriverApi::new();
        driver
            .mount_workspace("third".into(), "third".into(), &connector)
            .await
            .expect("mount discovered provider");
        let file = || "anymount-note.txt".into();
        assert_eq!(
            driver
                .read_text("third".into(), file())
                .await
                .expect("read seed"),
            "seed note"
        );
        driver
            .write_text("third".into(), file(), "edited".into())
            .await
            .expect("save note");
        assert_eq!(
            driver
                .read_text("third".into(), file())
                .await
                .expect("read updated note"),
            "edited"
        );
    }

    #[wasm_bindgen_test]
    fn operation_errors_preserve_names_and_messages() {
        let cases = [
            (
                connect_js_error(StorageAccessError::PermissionDenied),
                "NotAllowedError",
                "storage permission denied",
            ),
            (
                read_js_error(ReadFileAtError::NotFound),
                "NotFoundError",
                "file not found",
            ),
            (
                read_js_error(ReadFileAtError::PermissionDenied),
                "NotAllowedError",
                "permission denied",
            ),
            (
                read_js_error(ReadFileAtError::Authorization(
                    AuthorizationError::SignInRequired,
                )),
                "SignInRequiredError",
                "sign-in is required",
            ),
            (
                write_js_error(AuthorizationError::SignInRequired.into()),
                "SignInRequiredError",
                "sign-in is required",
            ),
            (
                start_write_file_js_error(StartWriteFileError::NotFound),
                "NotFoundError",
                "storage entry not found",
            ),
            (
                start_write_file_js_error(
                    StartWriteFileError::PermissionDenied,
                ),
                "NotAllowedError",
                "storage permission denied",
            ),
            (
                start_write_file_js_error(StartWriteFileError::NotAFile),
                "Error",
                "path is not a file",
            ),
            (
                write_js_error(WriteFileError::NotFound),
                "NotFoundError",
                "storage entry not found",
            ),
            (
                write_js_error(WriteFileError::PermissionDenied),
                "NotAllowedError",
                "storage permission denied",
            ),
            (
                write_js_error(WriteFileError::NotAFile),
                "Error",
                "path is not a file",
            ),
        ];
        for (value, name, message) in cases {
            let error: js_sys::Error = value.unchecked_into();
            assert_eq!(error.name(), name);
            assert_eq!(error.message(), message);
        }
    }
}

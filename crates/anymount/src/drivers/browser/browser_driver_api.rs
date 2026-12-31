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
        StartWriteFileError::PermissionDenied => Some("NotAllowedError"),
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
    use crate::{
        drivers::adapters::JsStorageHost, test_utils::mocks::FakeStorage,
    };
    use wasm_bindgen::JsCast;
    use wasm_bindgen_test::wasm_bindgen_test;

    #[wasm_bindgen_test]
    async fn saved_handle_queries_without_prompting_until_requested() {
        let storage = FakeStorage::default();
        storage.0.permission.set(Some(false));
        let connector =
            JsStorageConnector::from_test_connector(Box::new(storage.clone()));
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
        assert!(catalog.iter().map(|row| row["kind"].as_str()).eq([
            Some("empty"),
            Some("local"),
            Some("onedrive"),
            Some("test-memory"),
        ]));
        let kind = catalog
            .iter()
            .find(|row| row["kind"] == "test-memory")
            .expect("discover test provider");
        assert!(catalog.contains(&serde_json::json!({
            "kind": "local",
            "fields": [{"type": "directory", "key": "path", "label": "Folder"}]
        })));
        assert!(catalog.contains(&serde_json::json!({
            "kind": "empty",
            "fields": []
        })));
        assert!(catalog.contains(&serde_json::json!({
            "kind": "onedrive",
            "fields": [{
                "type": "text",
                "key": "client_id",
                "label": "Microsoft application (client) ID",
                "required": false
            }]
        })));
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
        let connector = JsStorageHost::new(Some("test-client".into()))
            .expect("host with a OneDrive default")
            .create_connector(
                &serde_json::Value::Object(config).to_string(),
                "third".into(),
            )
            .expect("construct discovered connector");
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

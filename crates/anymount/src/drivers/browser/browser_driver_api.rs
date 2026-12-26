use super::{BrowserDriver, BrowserMount, BrowserWorkspace};
use crate::domain::{
    ConnectStorageError, Mount, MountError, StartWriteFileError, Storage,
    StorageAccessError, StorageConnector, StoragePath, WriteFileError,
};
use futures::io::AsyncWriteExt;
use js_sys::{Function, Object, Promise, Reflect};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use wasm_bindgen::{JsCast, JsValue, prelude::wasm_bindgen};
use wasm_bindgen_futures::JsFuture;

type DirectoryConnector = fn(JsValue) -> Box<dyn StorageConnector>;

#[wasm_bindgen]
/// Exposes the browser driver to a static JavaScript application.
pub struct BrowserDriverApi {
    driver: BrowserDriver,
    handles: RefCell<HashMap<String, JsValue>>,
    directory_connector: DirectoryConnector,
}

impl BrowserDriverApi {
    /// Creates a browser driver with an injected directory connector.
    pub fn with_directory_connector(
        directory_connector: DirectoryConnector,
    ) -> Self {
        Self {
            driver: BrowserDriver::default(),
            handles: RefCell::default(),
            directory_connector,
        }
    }

    async fn directory_mount(
        &self,
        name: String,
        path: PathBuf,
        handle: JsValue,
    ) -> Result<BrowserMount, JsValue> {
        let storage = match (self.directory_connector)(handle).connect().await {
            Ok(storage) => Rc::from(storage),
            Err(error) => return Err(mount_js_error(path, error)),
        };
        Ok(BrowserMount::new(name, path, storage))
    }
}

#[wasm_bindgen]
impl BrowserDriverApi {
    /// Selects a directory and registers it as a browser workspace.
    ///
    /// # Errors
    ///
    /// Returns an error if the picker or permission check fails.
    pub async fn mount_workspace(
        &self,
        name: String,
        path: String,
    ) -> Result<(), JsValue> {
        let path = PathBuf::from(path);
        let handle = match pick_directory().await {
            Ok(handle) => handle,
            Err(error) => {
                let message =
                    Reflect::get(&error, &JsValue::from_str("message"))
                        .ok()
                        .and_then(|message| message.as_string())
                        .unwrap_or_else(|| format!("{error:?}"));
                return Err(mount_js_error(
                    path,
                    ConnectStorageError::Failed {
                        kind: "browser",
                        message,
                    },
                ));
            }
        };
        let mount = self.directory_mount(name, path, handle.clone()).await?;
        mount
            .connect()
            .await
            .map_err(|error| JsValue::from_str(&error.to_string()))?;
        self.register_workspace(mount, handle);
        Ok(())
    }

    /// Restores a workspace from a saved directory handle.
    ///
    /// # Errors
    ///
    /// Returns an error if the handle is missing or its permission query fails.
    pub async fn restore_workspace(
        &self,
        name: String,
        path: String,
        handle: JsValue,
    ) -> Result<bool, JsValue> {
        let mount = self
            .directory_mount(name, PathBuf::from(path), handle.clone())
            .await?;
        let connected = mount
            .check_access()
            .await
            .map_err(|error| JsValue::from_str(&error.to_string()))?;
        self.register_workspace(mount, handle);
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

    /// Disconnects a workspace while keeping its selected handle available.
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
        self.handles.borrow_mut().remove(&name);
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
        let path = StoragePath::try_from(PathBuf::from(file_name))
            .map_err(|error| JsValue::from_str(&error.to_string()))?;
        let storage = self.workspace(&name)?;
        let mut writer = Vec::new();
        let mut offset = 0;
        loop {
            let end = offset + 65536;
            let count = storage
                .read_file_at(path.clone(), &mut writer, offset..end)
                .await
                .map_err(|error| JsValue::from_str(&error.to_string()))?;
            offset += count;
            if count < 65536 {
                break;
            }
        }
        String::from_utf8(writer)
            .map_err(|error| JsValue::from_str(&error.to_string()))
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
        let path = StoragePath::try_from(PathBuf::from(file_name))
            .map_err(|error| JsValue::from_str(&error.to_string()))?;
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

    /// Returns the browser handle for a mounted workspace.
    ///
    /// # Errors
    ///
    /// Returns an error if the workspace is not mounted.
    pub fn directory_handle(&self, name: String) -> Result<JsValue, JsValue> {
        if !self.driver.mounts.borrow().contains_key(&name) {
            return Err(JsValue::from_str("browser workspace is not mounted"));
        }
        self.handles.borrow().get(&name).cloned().ok_or_else(|| {
            JsValue::from_str("workspace is not a browser directory")
        })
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
    fn register_workspace(&self, mount: BrowserMount, handle: JsValue) {
        self.driver.register(mount.name.clone(), mount.workspace);
        self.handles.borrow_mut().insert(mount.name, handle);
    }

    fn workspace(&self, name: &str) -> Result<BrowserWorkspace, JsValue> {
        self.driver
            .mounts
            .borrow()
            .get(name)
            .cloned()
            .ok_or_else(|| {
                JsValue::from_str("browser workspace is not mounted")
            })
    }
}

async fn pick_directory() -> Result<JsValue, JsValue> {
    let options = Object::new();
    Reflect::set(
        &options,
        &JsValue::from_str("mode"),
        &JsValue::from_str("readwrite"),
    )?;
    let global = js_sys::global();
    let picker: Function =
        Reflect::get(&global, &JsValue::from_str("showDirectoryPicker"))?
            .dyn_into()
            .map_err(|_| {
                JsValue::from_str("browser API method is unavailable")
            })?;
    let promise: Promise =
        picker.call1(&global, &options)?.dyn_into().map_err(|_| {
            JsValue::from_str("browser API did not return a promise")
        })?;
    JsFuture::from(promise).await
}

fn mount_js_error(path: PathBuf, error: ConnectStorageError) -> JsValue {
    JsValue::from_str(
        &MountError::CannotMountAtPath {
            path,
            message: error.to_string(),
        }
        .to_string(),
    )
}

fn connect_js_error(error: StorageAccessError) -> JsValue {
    let name = match error {
        StorageAccessError::PermissionDenied => Some("NotAllowedError"),
        _ => None,
    };
    js_error(&error.to_string(), name)
}

fn start_write_file_js_error(error: StartWriteFileError) -> JsValue {
    let name = match error {
        StartWriteFileError::NotFound => Some("NotFoundError"),
        StartWriteFileError::PermissionDenied => Some("NotAllowedError"),
        _ => None,
    };
    js_error(&error.to_string(), name)
}

fn write_js_error(error: WriteFileError) -> JsValue {
    let name = match error {
        WriteFileError::NotFound => Some("NotFoundError"),
        WriteFileError::PermissionDenied => Some("NotAllowedError"),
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
    use wasm_bindgen_test::wasm_bindgen_test;

    #[wasm_bindgen_test]
    async fn saved_handle_queries_without_prompting_until_requested() {
        let saved = Function::new_no_args(
            r#"
            return {
                permission: 'prompt',
                requests: 0,
                queryPermission: async function () { return this.permission; },
                requestPermission: async function () {
                    this.requests++;
                    return this.permission = 'granted';
                }
            };
            "#,
        )
        .call0(&JsValue::NULL)
        .expect("create saved handle");
        let requests = || {
            Reflect::get(&saved, &JsValue::from_str("requests"))
                .expect("permission request count")
                .as_f64()
        };
        let api = BrowserDriverApi::new();
        let name = "workspace".to_owned();

        assert!(
            !api.restore_workspace(name.clone(), name.clone(), saved.clone())
                .await
                .expect("restore ungranted handle")
        );
        assert_eq!(api.directory_handle(name.clone()).expect("handle"), saved);
        assert!(
            !api.connect_workspace(name.clone(), false)
                .await
                .expect("query without prompting")
        );
        assert!(!api.is_connected(name.clone()).expect("disconnected"));
        assert_eq!(requests(), Some(0.0));

        assert!(
            api.connect_workspace(name.clone(), true)
                .await
                .expect("request permission")
        );
        assert!(api.is_connected(name).expect("connected"));
        assert_eq!(requests(), Some(1.0));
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

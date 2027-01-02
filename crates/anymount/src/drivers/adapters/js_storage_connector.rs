use super::ReadOnlyPicker;
use crate::domain::{
    AccessMode, Authorization, AuthorizationAttempt, AuthorizationError,
    ConnectStorageError, CreateFolderPickerError, FolderPicker,
    FolderSelection, ReadDirError, Storage, StorageConfig, StorageConnector,
    StorageKind, StoragePath,
};
use crate::mount::restrict_storage;
use futures::StreamExt;
use js_sys::{Function, Object, Reflect};
use serde::{Deserialize, de::value::StrDeserializer};
use std::{
    cell::{Cell, RefCell},
    fmt,
    path::PathBuf,
};
use wasm_bindgen::{JsCast, JsValue, prelude::wasm_bindgen};

/// Configures workspace storage and handles redirect sign-in for JavaScript.
#[wasm_bindgen]
pub struct JsStorageConnector {
    connector: Box<dyn StorageConnector>,
    mode: AccessMode,
    redirect: RedirectSession,
}

impl fmt::Debug for JsStorageConnector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JsStorageConnector").finish_non_exhaustive()
    }
}

#[wasm_bindgen]
impl JsStorageConnector {
    /// Lists the storage kinds registered for discovery in this build.
    ///
    /// Entries include the config kind and typed public setup fields.
    /// Text fields report whether setup requires an explicit value.
    /// No provider is contacted.
    ///
    /// # Errors
    ///
    /// Returns an error if the list cannot be encoded for JavaScript.
    #[wasm_bindgen(js_name = storageKinds)]
    pub fn storage_kinds() -> Result<JsValue, JsValue> {
        let mut kinds = StorageKind::list();
        kinds.sort_unstable_by_key(|entry| entry.kind());
        if let Some(pair) = kinds
            .windows(2)
            .find(|pair| pair[0].kind() == pair[1].kind())
        {
            return Err(js_error(
                "SetupError",
                &format!("duplicate storage registration {}", pair[0].kind()),
            ));
        }
        kinds.retain(|entry| entry.fields().is_some());
        let json = serde_json::to_string(&kinds)
            .map_err(|error| js_error("SetupError", &error.to_string()))?;
        js_sys::JSON::parse(&json)
    }

    /// Creates a connector from tagged storage JSON and a stable record identity.
    ///
    /// Pass `"read"` or `"read_write"` separately from the provider JSON.
    ///
    /// # Errors
    ///
    /// Returns `SetupError` for missing or invalid input.
    #[wasm_bindgen(constructor)]
    pub fn new(
        config_json: &str,
        identity: String,
        access_mode: &str,
    ) -> Result<Self, JsValue> {
        let mode = parse_access_mode(access_mode)?;
        let config: Box<dyn StorageConfig> = serde_json::from_str(config_json)
            .map_err(|_| authorization_error(AuthorizationError::Setup))?;
        let redirect =
            RedirectSession::new("anymount.storage.redirect", &identity)?;
        let connector = config
            .create_connector(identity)
            .map_err(connector_setup_error)?;
        Ok(Self {
            connector,
            mode,
            redirect,
        })
    }

    /// Lists a storage-relative directory as JSON entry records.
    ///
    /// Pass an empty path to list the storage root.
    ///
    /// # Errors
    ///
    /// Returns an error if sign-in, connection, path validation, or listing
    /// fails.
    #[wasm_bindgen(js_name = readDir)]
    pub async fn read_dir(&self, path: &str) -> Result<String, JsValue> {
        let path =
            StoragePath::try_from(PathBuf::from(path)).map_err(|_| {
                js_error("InvalidPathError", "invalid storage path")
            })?;
        let storage = self.connect().await?;
        let mut stream =
            storage.read_dir(path).await.map_err(read_dir_error)?;
        let mut entries = Vec::new();
        while let Some(entry) = stream.next().await {
            let entry = entry.map_err(read_dir_error)?;
            entries.push(DirectoryEntry {
                name: entry.file_name(),
                is_dir: entry.is_dir(),
                size: entry.size(),
            });
        }
        serde_json::to_string(&entries).map_err(|_| {
            js_error("StorageError", "directory could not be encoded")
        })
    }

    /// Stores the continuation in this tab and returns the sign-in URL.
    ///
    /// # Errors
    ///
    /// Rejects unsupported sign-in, invalid redirects, unavailable tab storage,
    /// or a changed grant.
    #[wasm_bindgen(js_name = beginRedirect)]
    pub async fn begin_redirect(
        &self,
        redirect_uri: &str,
    ) -> Result<String, JsValue> {
        let authorization = self
            .connector
            .authorization()
            .ok_or_else(unsupported_redirect)?;
        self.redirect
            .begin(authorization, redirect_uri, self.mode)
            .await
    }

    /// Completes the current page's redirect sign-in.
    ///
    /// # Errors
    ///
    /// Returns an error if the callback cannot complete.
    #[wasm_bindgen(js_name = completeRedirect)]
    pub async fn complete_redirect(&self) -> Result<(), JsValue> {
        let authorization = self
            .connector
            .authorization()
            .ok_or_else(unsupported_redirect)?;
        self.redirect.complete(authorization, self.mode).await
    }
}

impl JsStorageConnector {
    /// Opens storage through the configured connector.
    ///
    /// # Errors
    ///
    /// Returns an error if sign-in or input is required, or connection fails.
    pub async fn connect(&self) -> Result<Box<dyn Storage>, JsValue> {
        self.connector
            .connect()
            .await
            .map(|storage| restrict_storage(storage, self.mode))
            .map_err(|error| match error {
                ConnectStorageError::NotAuthenticated { .. } => {
                    authorization_error(AuthorizationError::SignInRequired)
                }
                ConnectStorageError::Failed { .. } => {
                    js_error("StorageConnectionError", &error.to_string())
                }
                ConnectStorageError::MissingInput { .. } => {
                    js_error("SetupError", &error.to_string())
                }
            })
    }

    #[cfg(test)]
    pub fn from_test_connector(
        connector: Box<dyn StorageConnector>,
        mode: AccessMode,
    ) -> Self {
        Self {
            connector,
            mode,
            redirect: RedirectSession::with_storage_key(JsValue::UNDEFINED),
        }
    }
}

#[derive(serde::Serialize)]
struct DirectoryEntry {
    name: String,
    is_dir: bool,
    size: Option<u64>,
}

/// Browses storage folders and configures a mount for the selection.
#[wasm_bindgen]
pub struct JsFolderPicker {
    picker: Box<dyn FolderPicker>,
    mode: AccessMode,
    redirect: RedirectSession,
}

impl fmt::Debug for JsFolderPicker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JsFolderPicker").finish_non_exhaustive()
    }
}

#[wasm_bindgen]
impl JsFolderPicker {
    /// Creates a folder picker from tagged storage JSON and a stable identity.
    ///
    /// Pass `"read"` or `"read_write"` separately from the provider JSON.
    ///
    /// # Errors
    ///
    /// Returns `NotSupportedError` if the config has no folder picker, or
    /// `SetupError` if the config, identity, or access mode is invalid.
    #[wasm_bindgen(constructor)]
    pub fn new(
        config_json: &str,
        identity: String,
        access_mode: &str,
    ) -> Result<Self, JsValue> {
        let mode = parse_access_mode(access_mode)?;
        let config: Box<dyn StorageConfig> = serde_json::from_str(config_json)
            .map_err(|_| authorization_error(AuthorizationError::Setup))?;
        let redirect =
            RedirectSession::new("anymount.folder-picker.redirect", &identity)?;
        let picker = config.create_folder_picker(identity).map_err(
            |error| match error {
                CreateFolderPickerError::NotSupported => {
                    js_error("NotSupportedError", &error.to_string())
                }
                CreateFolderPickerError::Authorization(error) => {
                    authorization_error(error)
                }
            },
        )?;
        Ok(Self {
            picker: ReadOnlyPicker::restrict(picker, mode),
            mode,
            redirect,
        })
    }

    /// Stores the setup continuation and returns the sign-in URL.
    ///
    /// # Errors
    ///
    /// Rejects unsupported sign-in, invalid redirects, unavailable tab storage,
    /// or a changed grant.
    #[wasm_bindgen(js_name = beginRedirect)]
    pub async fn begin_redirect(
        &self,
        redirect_uri: &str,
    ) -> Result<String, JsValue> {
        let authorization = self
            .picker
            .authorization()
            .ok_or_else(unsupported_redirect)?;
        self.redirect
            .begin(authorization, redirect_uri, self.mode)
            .await
    }

    /// Completes setup sign-in without opening storage.
    ///
    /// # Errors
    ///
    /// Returns an error if the callback cannot complete.
    #[wasm_bindgen(js_name = completeRedirect)]
    pub async fn complete_redirect(&self) -> Result<(), JsValue> {
        let authorization = self
            .picker
            .authorization()
            .ok_or_else(unsupported_redirect)?;
        self.redirect.complete(authorization, self.mode).await
    }

    /// Lists child folders as JSON records with opaque IDs and names.
    ///
    /// Omit the parent ID to list root folders.
    ///
    /// # Errors
    ///
    /// Returns an error if the parent is invalid or listing fails.
    pub async fn list(
        &self,
        parent_id: Option<String>,
    ) -> Result<String, JsValue> {
        let folders = self
            .picker
            .list(parent_id.as_deref())
            .await
            .map_err(authorization_error)?;
        encode_picker_result(&folders)
    }

    /// Creates a folder and returns its opaque ID and name as JSON.
    ///
    /// Omit the parent ID to create a folder at the root.
    ///
    /// # Errors
    ///
    /// Returns an error if the parent is invalid or creation fails.
    pub async fn create(
        &self,
        name: &str,
        parent_id: Option<String>,
    ) -> Result<String, JsValue> {
        let folder = self
            .picker
            .create(parent_id.as_deref(), name)
            .await
            .map_err(authorization_error)?;
        encode_picker_result(&folder)
    }

    /// Returns a folder selection as JSON.
    ///
    /// Pass `"read"` or `"read_write"`. The result contains tagged storage
    /// `config`, the selected `access_mode`, and any `permission_id`.
    ///
    /// # Errors
    ///
    /// Returns an error if the mode is invalid or selection or encoding fails.
    pub async fn select(
        &self,
        folder_id: &str,
        access_mode: &str,
    ) -> Result<String, JsValue> {
        let access_mode = parse_access_mode(access_mode)?;
        let selection = self
            .picker
            .select(folder_id, access_mode == AccessMode::ReadWrite)
            .await
            .map_err(authorization_error)?;
        encode_picker_result(&JsFolderSelection {
            selection,
            access_mode,
        })
    }
}

#[derive(serde::Serialize)]
struct JsFolderSelection {
    #[serde(flatten)]
    selection: FolderSelection,
    access_mode: AccessMode,
}

fn parse_access_mode(mode: &str) -> Result<AccessMode, JsValue> {
    AccessMode::deserialize(StrDeserializer::<serde::de::value::Error>::new(
        mode,
    ))
    .map_err(|_| authorization_error(AuthorizationError::Setup))
}

struct RedirectSession {
    continuation: RefCell<Option<(String, AuthorizationAttempt)>>,
    redirect_sequence: Cell<u64>,
    storage_key: JsValue,
}

impl RedirectSession {
    fn new(namespace: &str, identity: &str) -> Result<Self, JsValue> {
        if identity.is_empty() || identity.len() > 256 {
            return Err(authorization_error(AuthorizationError::Setup));
        }
        Ok(Self::with_storage_key(JsValue::from_str(&format!(
            "{namespace}:{identity}"
        ))))
    }

    fn with_storage_key(storage_key: JsValue) -> Self {
        Self {
            continuation: RefCell::new(None),
            redirect_sequence: Cell::new(0),
            storage_key,
        }
    }

    async fn begin(
        &self,
        authorization: &dyn Authorization,
        redirect_uri: &str,
        mode: AccessMode,
    ) -> Result<String, JsValue> {
        let flow = authorization.redirect().ok_or_else(unsupported_redirect)?;
        validate_redirect_origin(redirect_uri)?;
        if authorization.credential_snapshot(0).is_some() {
            return Err(js_error(
                "SetupError",
                "credentials changed; create a new instance",
            ));
        }
        let previous_record = self.call_session_storage("getItem", None)?;
        let sequence = self.redirect_sequence.get().wrapping_add(1);
        self.redirect_sequence.set(sequence);
        let redirect = flow
            .begin_redirect(redirect_uri, mode)
            .await
            .map_err(authorization_error)?;
        let save_continuation = || {
            if self.redirect_sequence.get() != sequence
                || authorization.credential_snapshot(0).is_some()
                || !Object::is(
                    &previous_record,
                    &self.call_session_storage("getItem", None)?,
                )
            {
                return Err(authorization_error(AuthorizationError::Cancelled));
            }
            self.call_session_storage(
                "setItem",
                Some(&JsValue::from_str(&redirect.continuation)),
            )
        };
        if let Err(error) = save_continuation() {
            authorization.cancel(redirect.attempt);
            return Err(error);
        }
        self.continuation
            .replace(Some((redirect.continuation, redirect.attempt)));
        Ok(redirect.authorization_url)
    }

    async fn complete(
        &self,
        authorization: &dyn Authorization,
        mode: AccessMode,
    ) -> Result<(), JsValue> {
        let flow = authorization.redirect().ok_or_else(unsupported_redirect)?;
        let callback = location_href()?;
        let record = self.load_continuation()?.ok_or_else(|| {
            authorization_error(AuthorizationError::InvalidCallback)
        })?;
        let already_active = self
            .continuation
            .borrow()
            .as_ref()
            .is_some_and(|(current, _)| current == &record);
        if !already_active {
            if let Some((_, attempt)) = self.continuation.take() {
                authorization.cancel(attempt);
            }
            let attempt = flow
                .resume_redirect(&record, mode)
                .map_err(authorization_error)?;
            self.continuation.replace(Some((record.clone(), attempt)));
        }
        let exchange = flow
            .claim_redirect(&callback)
            .map_err(authorization_error)?;
        self.continuation.take();
        // A history error must not leave a claimed attempt resumable.
        let clear_result = clear_callback_url(&callback);
        if self.load_continuation()?.as_ref() != Some(&record) {
            return Err(authorization_error(
                AuthorizationError::InvalidCallback,
            ));
        }
        self.call_session_storage("removeItem", None)?;
        clear_result?;
        exchange.await.map_err(authorization_error)
    }

    fn call_session_storage(
        &self,
        name: &str,
        value: Option<&JsValue>,
    ) -> Result<JsValue, JsValue> {
        let failure = || {
            js_error(
                "ContinuationStorageError",
                "temporary authorization storage failed",
            )
        };
        let storage = Reflect::get(
            &js_sys::global(),
            &JsValue::from_str("sessionStorage"),
        )
        .map_err(|_| failure())?;
        let function = js_method(&storage, name).map_err(|_| failure())?;
        match value {
            Some(value) => function.call2(&storage, &self.storage_key, value),
            None => function.call1(&storage, &self.storage_key),
        }
        .map_err(|_| failure())
    }

    fn load_continuation(&self) -> Result<Option<String>, JsValue> {
        let value = self.call_session_storage("getItem", None)?;
        if value.is_null() {
            return Ok(None);
        }
        value.as_string().map(Some).ok_or_else(|| {
            authorization_error(AuthorizationError::InvalidCallback)
        })
    }
}

fn unsupported_redirect() -> JsValue {
    js_error(
        "NotSupportedError",
        "storage does not support redirect sign-in",
    )
}

fn encode_picker_result(
    value: &impl serde::Serialize,
) -> Result<String, JsValue> {
    serde_json::to_string(value).map_err(|_| {
        js_error("StorageError", "folder picker result could not be encoded")
    })
}

fn read_dir_error(error: ReadDirError) -> JsValue {
    match error {
        ReadDirError::Authorization(error) => authorization_error(error),
        ReadDirError::NotFound => {
            js_error("NotFoundError", "directory not found")
        }
        ReadDirError::NotADirectory => {
            js_error("TypeMismatchError", "path is not a directory")
        }
        ReadDirError::PermissionDenied => {
            js_error("PermissionDeniedError", "storage permission denied")
        }
        ReadDirError::Disconnected => {
            js_error("DisconnectedError", "storage is disconnected")
        }
        _ => js_error("StorageError", "directory could not be read"),
    }
}

fn connector_setup_error(error: ConnectStorageError) -> JsValue {
    match error {
        ConnectStorageError::Failed { message, .. } => {
            js_error("SetupError", &message)
        }
        ConnectStorageError::MissingInput { .. } => {
            js_error("SetupError", &error.to_string())
        }
        ConnectStorageError::NotAuthenticated { .. } => {
            authorization_error(AuthorizationError::SignInRequired)
        }
    }
}

fn authorization_error(error: AuthorizationError) -> JsValue {
    let name = match error {
        AuthorizationError::Temporary => "TemporaryError",
        AuthorizationError::Setup => "SetupError",
        AuthorizationError::SignInRequired => "SignInRequiredError",
        AuthorizationError::PermissionDenied => "PermissionDeniedError",
        AuthorizationError::Declined => "DeclinedError",
        AuthorizationError::Expired => "ExpiredError",
        AuthorizationError::Cancelled => "CancelledError",
        AuthorizationError::InvalidCallback => "InvalidCallbackError",
    };
    js_error(name, &error.to_string())
}

fn js_error(name: &str, message: &str) -> JsValue {
    let error = js_sys::Error::new(message);
    error.set_name(name);
    error.into()
}

fn js_method(receiver: &JsValue, name: &str) -> Result<Function, JsValue> {
    Reflect::get(receiver, &JsValue::from_str(name))?.dyn_into()
}

fn location_href() -> Result<String, JsValue> {
    let failure = || js_error("SetupError", "callback location unavailable");
    let location =
        Reflect::get(&js_sys::global(), &JsValue::from_str("location"))
            .map_err(|_| failure())?;
    Reflect::get(&location, &JsValue::from_str("href"))
        .map_err(|_| failure())?
        .as_string()
        .ok_or_else(failure)
}

fn validate_redirect_origin(redirect_uri: &str) -> Result<(), JsValue> {
    let invalid = || authorization_error(AuthorizationError::Setup);
    let redirect = url::Url::parse(redirect_uri).map_err(|_| invalid())?;
    let current = url::Url::parse(&location_href()?).map_err(|_| invalid())?;
    if !matches!(redirect.scheme(), "http" | "https")
        || !matches!(current.scheme(), "http" | "https")
        || redirect.origin() != current.origin()
        || !redirect.username().is_empty()
        || redirect.password().is_some()
        || redirect.query().is_some()
        || redirect.fragment().is_some()
    {
        return Err(invalid());
    }
    Ok(())
}

fn clear_callback_url(callback: &str) -> Result<(), JsValue> {
    if location_href()? != callback {
        return Err(authorization_error(AuthorizationError::InvalidCallback));
    }
    let mut url = url::Url::parse(callback).map_err(|_| {
        authorization_error(AuthorizationError::InvalidCallback)
    })?;
    url.set_query(None);
    url.set_fragment(None);
    let failure = || {
        js_error(
            "SetupError",
            "could not clear the callback URL; start sign-in again",
        )
    };
    let history =
        Reflect::get(&js_sys::global(), &JsValue::from_str("history"))
            .map_err(|_| failure())?;
    let replace = js_method(&history, "replaceState").map_err(|_| failure())?;
    let state = Reflect::get(&history, &JsValue::from_str("state"))
        .map_err(|_| failure())?;
    replace
        .call3(
            &history,
            &state,
            &JsValue::from_str(""),
            &JsValue::from_str(url.as_str()),
        )
        .map_err(|_| failure())?;
    Ok(())
}

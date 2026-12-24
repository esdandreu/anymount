use crate::domain::{
    Authorization, AuthorizationAttempt, AuthorizationError,
    ConnectStorageError, ReadDirError, ReadFileAtError,
    RedirectAuthorizationFlow, Storage, StorageConfig, StorageConnector,
    StoragePath,
};
use futures::StreamExt;
use js_sys::{Function, Object, Reflect};
use serde_json::json;
use std::{
    cell::{Cell, RefCell},
    fmt,
    path::PathBuf,
};
use wasm_bindgen::{JsCast, JsValue, prelude::wasm_bindgen};

/// Opens storage and handles optional redirect sign-in for JavaScript.
#[wasm_bindgen]
pub struct JsStorageConnector {
    connector: Box<dyn StorageConnector>,
    continuation: RefCell<Option<(String, AuthorizationAttempt)>>,
    redirect_sequence: Cell<u64>,
    storage_key: JsValue,
}

impl fmt::Debug for JsStorageConnector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JsStorageConnector").finish_non_exhaustive()
    }
}

#[wasm_bindgen]
impl JsStorageConnector {
    /// Creates a connector from tagged storage JSON and a stable record identity.
    ///
    /// # Errors
    ///
    /// Returns `SetupError` for missing or invalid input.
    #[wasm_bindgen(constructor)]
    pub fn new(config_json: &str, identity: String) -> Result<Self, JsValue> {
        let config: Box<dyn StorageConfig> = serde_json::from_str(config_json)
            .map_err(|_| authorization_error(AuthorizationError::Setup))?;
        if identity.is_empty() || identity.len() > 256 {
            return Err(authorization_error(AuthorizationError::Setup));
        }
        let storage_key =
            JsValue::from_str(&format!("anymount.storage.redirect:{identity}"));
        Ok(Self {
            connector: config.create_connector(identity),
            continuation: RefCell::new(None),
            redirect_sequence: Cell::new(0),
            storage_key,
        })
    }

    /// Opens a read handle without starting redirect sign-in.
    ///
    /// # Errors
    ///
    /// Returns an error if sign-in is required or the provider cannot open
    /// storage.
    pub async fn open(&self) -> Result<JsStorage, JsValue> {
        let storage = self.connector.connect().await.map_err(|error| {
            authorization_error(match error {
                ConnectStorageError::NotAuthenticated { .. } => {
                    AuthorizationError::SignInRequired
                }
                ConnectStorageError::Failed { .. } => AuthorizationError::Setup,
            })
        })?;
        Ok(JsStorage { storage })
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
        let (authorization, flow) = self.redirect_flow()?;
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
            .begin_redirect(redirect_uri)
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

    /// Completes the current page's redirect and opens a read handle.
    ///
    /// # Errors
    ///
    /// Returns an error if the callback cannot complete or storage cannot open.
    /// If sign-in succeeded but opening failed, retry `open`.
    #[wasm_bindgen(js_name = completeRedirect)]
    pub async fn complete_redirect(&self) -> Result<JsStorage, JsValue> {
        let (authorization, flow) = self.redirect_flow()?;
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
            let attempt =
                flow.resume_redirect(&record).map_err(authorization_error)?;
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
        exchange.await.map_err(authorization_error)?;
        self.open().await
    }
}

/// Exposes direct reads from an opened storage handle to JavaScript.
#[wasm_bindgen]
pub struct JsStorage {
    storage: Box<dyn Storage>,
}

impl fmt::Debug for JsStorage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JsStorage").finish_non_exhaustive()
    }
}

#[wasm_bindgen]
impl JsStorage {
    /// Lists a storage-relative directory as JSON entry records.
    ///
    /// # Errors
    ///
    /// Returns an error if authorization, path validation, or listing fails.
    #[wasm_bindgen(js_name = readDir)]
    pub async fn read_dir(&self, path: &str) -> Result<String, JsValue> {
        let path = storage_path(path)?;
        let mut stream =
            self.storage.read_dir(path).await.map_err(read_dir_error)?;
        let mut entries = Vec::new();
        while let Some(entry) = stream.next().await {
            let entry = entry.map_err(read_dir_error)?;
            entries.push(json!({
                "name": entry.file_name(),
                "is_dir": entry.is_dir(),
                "size": entry.size(),
            }));
        }
        serde_json::to_string(&entries).map_err(|_| {
            js_error("StorageError", "directory could not be encoded")
        })
    }

    /// Reads up to 65,536 bytes into a JavaScript `Uint8Array`.
    ///
    /// # Errors
    ///
    /// Returns an error if authorization, path or range validation, or reading
    /// fails.
    #[wasm_bindgen(js_name = readFile)]
    pub async fn read_file(
        &self,
        path: &str,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, JsValue> {
        let path = storage_path(path)?;
        if u64::from(length) > crate::domain::MAX_READ_FILE_AT_RANGE_SIZE as u64
        {
            return Err(js_error("RangeError", "file range is too large"));
        }
        let end = offset
            .checked_add(u64::from(length))
            .ok_or_else(|| js_error("RangeError", "invalid file range"))?;
        let mut writer = Vec::with_capacity(length as usize);
        self.storage
            .read_file_at(path, &mut writer, offset..end)
            .await
            .map_err(read_file_error)?;
        Ok(writer)
    }
}

impl JsStorageConnector {
    fn redirect_flow(
        &self,
    ) -> Result<(&dyn Authorization, &dyn RedirectAuthorizationFlow), JsValue>
    {
        let unsupported = || {
            js_error(
                "NotSupportedError",
                "storage does not support redirect sign-in",
            )
        };
        let authorization =
            self.connector.authorization().ok_or_else(unsupported)?;
        let flow = authorization.redirect().ok_or_else(unsupported)?;
        Ok((authorization, flow))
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

fn storage_path(path: &str) -> Result<StoragePath, JsValue> {
    StoragePath::try_from(PathBuf::from(path))
        .map_err(|_| js_error("InvalidPathError", "invalid storage path"))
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

fn read_file_error(error: ReadFileAtError) -> JsValue {
    match error {
        ReadFileAtError::Authorization(error) => authorization_error(error),
        ReadFileAtError::NotFound => {
            js_error("NotFoundError", "file not found")
        }
        ReadFileAtError::NotAFile => {
            js_error("TypeMismatchError", "path is not a file")
        }
        ReadFileAtError::PermissionDenied => {
            js_error("PermissionDeniedError", "storage permission denied")
        }
        ReadFileAtError::Disconnected => {
            js_error("DisconnectedError", "storage is disconnected")
        }
        ReadFileAtError::RangeNotSatisfiable => {
            js_error("RangeError", "invalid file range")
        }
        _ => js_error("StorageError", "file could not be read"),
    }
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

#[cfg(test)]
#[path = "js_storage_tests.rs"]
mod tests;

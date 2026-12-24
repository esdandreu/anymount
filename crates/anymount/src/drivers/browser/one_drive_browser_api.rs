use crate::domain::{
    Authorization, AuthorizationAttempt, AuthorizationError,
    ConnectStorageError, ReadDirError, ReadFileAtError,
    RedirectAuthorizationFlow, Storage, StoragePath,
};
use crate::storages::onedrive::{
    OneDriveConfig, OneDriveConnector, OneDriveStorage,
};
use futures::StreamExt;
use js_sys::{Function, Reflect};
use serde_json::json;
use std::{cell::RefCell, fmt, path::PathBuf};
use wasm_bindgen::{JsCast, JsValue, prelude::wasm_bindgen};

/// Exposes OneDrive redirect sign-in and direct reads to JavaScript.
#[wasm_bindgen]
pub struct OneDriveBrowserApi {
    connector: OneDriveConnector,
    initial_generation: u64,
    continuation: RefCell<Option<(String, AuthorizationAttempt)>>,
    storage_key: JsValue,
}

impl fmt::Debug for OneDriveBrowserApi {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OneDriveBrowserApi").finish_non_exhaustive()
    }
}

#[wasm_bindgen]
impl OneDriveBrowserApi {
    /// Opens a connector with the host's configuration and stable identity.
    ///
    /// # Errors
    ///
    /// Returns `SetupError` for invalid configuration or identity.
    #[wasm_bindgen(constructor)]
    pub fn new(config_json: &str, identity: String) -> Result<Self, JsValue> {
        let config: OneDriveConfig = serde_json::from_str(config_json)
            .map_err(|_| authorization_error(AuthorizationError::Setup))?;
        if identity.is_empty() || identity.len() > 256 {
            return Err(authorization_error(AuthorizationError::Setup));
        }
        let storage_key = JsValue::from_str(&format!(
            "anymount.onedrive.redirect:{identity}"
        ));
        let connector = config
            .into_connector(identity)
            .map_err(authorization_error)?;
        Ok(Self {
            initial_generation: connector.status().generation,
            connector,
            continuation: RefCell::new(None),
            storage_key,
        })
    }

    /// Stores the continuation in this tab and returns the sign-in URL.
    ///
    /// # Errors
    ///
    /// Rejects invalid redirects, unavailable storage, or a changed grant.
    #[wasm_bindgen(js_name = beginRedirect)]
    pub async fn begin_redirect(
        &self,
        redirect_uri: &str,
    ) -> Result<String, JsValue> {
        validate_redirect_origin(redirect_uri)?;
        if self.connector.status().generation != self.initial_generation {
            return Err(js_error(
                "SetupError",
                "credentials changed; create a new instance",
            ));
        }
        let redirect = self
            .connector
            .begin_redirect(redirect_uri)
            .await
            .map_err(authorization_error)?;
        self.continuation.borrow_mut().take();
        if self.connector.status().generation != self.initial_generation {
            self.connector.cancel(redirect.attempt);
            return Err(authorization_error(AuthorizationError::Cancelled));
        }
        if let Err(error) = self.store_continuation(&redirect.continuation) {
            self.connector.cancel(redirect.attempt);
            return Err(error);
        }
        *self.continuation.borrow_mut() =
            Some((redirect.continuation, redirect.attempt));
        Ok(redirect.authorization_url)
    }

    /// Consumes the matching callback at the current page URL.
    ///
    /// # Errors
    ///
    /// Returns an error if the callback is invalid, the continuation cannot be
    /// consumed, or the provider does not complete sign-in.
    #[wasm_bindgen(js_name = completeRedirect)]
    pub async fn complete_redirect(&self) -> Result<(), JsValue> {
        let callback = location_href()?;
        let record = self.load_continuation()?.ok_or_else(|| {
            authorization_error(AuthorizationError::InvalidCallback)
        })?;
        if self
            .continuation
            .borrow()
            .as_ref()
            .is_none_or(|(current, _)| current != &record)
        {
            if let Some((_, attempt)) = self.continuation.borrow_mut().take() {
                self.connector.cancel(attempt);
            }
            let attempt = self
                .connector
                .resume_redirect(&record)
                .map_err(authorization_error)?;
            *self.continuation.borrow_mut() = Some((record.clone(), attempt));
        }
        self.connector
            .validate_redirect_callback(&callback)
            .map_err(authorization_error)?;
        clear_callback_url(&callback)?;
        if self.load_continuation()?.as_ref() != Some(&record) {
            return Err(authorization_error(
                AuthorizationError::InvalidCallback,
            ));
        }
        let exchange = RedirectAuthorizationFlow::claim_redirect(
            &self.connector,
            &callback,
        )
        .map_err(authorization_error)?;
        self.continuation.borrow_mut().take();
        self.storage_call("removeItem", None)?;
        exchange.await.map_err(authorization_error)
    }

    /// Lists a storage-relative directory as JSON entry records.
    ///
    /// # Errors
    ///
    /// Returns an error if authorization, path validation, or listing fails.
    #[wasm_bindgen(js_name = readDir)]
    pub async fn read_dir(&self, path: &str) -> Result<String, JsValue> {
        let storage = self.open_storage()?;
        let mut stream = storage
            .read_dir(storage_path(path)?)
            .await
            .map_err(read_dir_error)?;
        let mut entries = Vec::new();
        while let Some(entry) = stream.next().await {
            let entry = entry.map_err(read_dir_error)?;
            entries.push(json!({"name": entry.file_name(), "is_dir": entry.is_dir(), "size": entry.size()}));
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
        let storage = self.open_storage()?;
        let path = storage_path(path)?;
        if u64::from(length) > crate::domain::MAX_READ_FILE_AT_RANGE_SIZE as u64
        {
            return Err(js_error("RangeError", "file range is too large"));
        }
        let end = offset
            .checked_add(u64::from(length))
            .ok_or_else(|| js_error("RangeError", "invalid file range"))?;
        let mut writer = Vec::with_capacity(length as usize);
        storage
            .read_file_at(path, &mut writer, offset..end)
            .await
            .map_err(read_file_error)?;
        Ok(writer)
    }
}

impl OneDriveBrowserApi {
    fn open_storage(&self) -> Result<OneDriveStorage, JsValue> {
        self.connector.connect().map_err(|error| match error {
            ConnectStorageError::NotAuthenticated { .. } => {
                authorization_error(AuthorizationError::SignInRequired)
            }
            _ => authorization_error(AuthorizationError::Setup),
        })
    }

    fn storage_call(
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
        let function = Reflect::get(&storage, &JsValue::from_str(name))
            .map_err(|_| failure())?
            .dyn_into::<Function>()
            .map_err(|_| failure())?;
        match value {
            Some(value) => function.call2(&storage, &self.storage_key, value),
            None => function.call1(&storage, &self.storage_key),
        }
        .map_err(|_| failure())
    }

    fn load_continuation(&self) -> Result<Option<String>, JsValue> {
        let value = self.storage_call("getItem", None)?;
        if value.is_null() {
            return Ok(None);
        }
        value.as_string().map(Some).ok_or_else(|| {
            authorization_error(AuthorizationError::InvalidCallback)
        })
    }

    fn store_continuation(&self, value: &str) -> Result<(), JsValue> {
        self.storage_call("setItem", Some(&JsValue::from_str(value)))?;
        Ok(())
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
    let failure = || js_error("SetupError", "callback history unavailable");
    let history =
        Reflect::get(&js_sys::global(), &JsValue::from_str("history"))
            .map_err(|_| failure())?;
    let replace = Reflect::get(&history, &JsValue::from_str("replaceState"))
        .map_err(|_| failure())?
        .dyn_into::<Function>()
        .map_err(|_| failure())?;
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
#[path = "onedrive_browser_api_tests.rs"]
mod tests;

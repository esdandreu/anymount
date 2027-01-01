use crate::domain::{
    Authorization, AuthorizationAttempt, AuthorizationError,
    ConnectStorageError, RedirectAuthorizationFlow, Storage, StorageConfig,
    StorageConnector, StorageKind,
};
use js_sys::{Function, Object, Reflect};
use std::{
    cell::{Cell, RefCell},
    fmt,
};
use wasm_bindgen::{JsCast, JsValue, prelude::wasm_bindgen};

/// Configures workspace storage and handles redirect sign-in for JavaScript.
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
    /// Creates a connector from tagged storage JSON and a stable identity.
    ///
    /// # Errors
    ///
    /// Returns `SetupError` if configuration or identity is missing or invalid.
    #[wasm_bindgen(constructor)]
    pub fn new(config_json: &str, identity: String) -> Result<Self, JsValue> {
        let config: Box<dyn StorageConfig> = serde_json::from_str(config_json)
            .map_err(|_| authorization_error(AuthorizationError::Setup))?;
        if identity.is_empty() || identity.len() > 256 {
            return Err(authorization_error(AuthorizationError::Setup));
        }
        let storage_key =
            JsValue::from_str(&format!("anymount.storage.redirect:{identity}"));
        let connector = config
            .create_connector(identity)
            .map_err(connector_setup_error)?;
        Ok(Self::with_connector(connector, storage_key))
    }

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

    /// Completes the current page's redirect sign-in.
    ///
    /// # Errors
    ///
    /// Returns an error if the callback cannot complete.
    #[wasm_bindgen(js_name = completeRedirect)]
    pub async fn complete_redirect(&self) -> Result<(), JsValue> {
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
        Ok(())
    }
}

impl JsStorageConnector {
    /// Opens storage through the configured connector.
    ///
    /// # Errors
    ///
    /// Returns an error if sign-in or input is required, or connection fails.
    pub async fn connect(&self) -> Result<Box<dyn Storage>, JsValue> {
        self.connector.connect().await.map_err(|error| match error {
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

    fn with_connector(
        connector: Box<dyn StorageConnector>,
        storage_key: JsValue,
    ) -> Self {
        Self {
            connector,
            continuation: RefCell::new(None),
            redirect_sequence: Cell::new(0),
            storage_key,
        }
    }

    #[cfg(test)]
    pub fn from_test_connector(connector: Box<dyn StorageConnector>) -> Self {
        Self::with_connector(connector, JsValue::UNDEFINED)
    }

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

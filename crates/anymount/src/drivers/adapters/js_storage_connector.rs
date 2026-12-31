use crate::domain::{
    Authorization, AuthorizationAttempt, AuthorizationError,
    ConnectStorageError, RedirectAuthorizationFlow, Storage, StorageConfig,
    StorageConnector, StorageKind,
};
use crate::storages::OneDriveStorage;
use js_sys::{Function, Object, Reflect};
use std::{
    cell::{Cell, RefCell},
    fmt,
};
use wasm_bindgen::{JsCast, JsValue, prelude::wasm_bindgen};

/// Creates JavaScript storage connectors with application defaults.
#[derive(Debug)]
#[wasm_bindgen]
pub struct JsStorageHost {
    onedrive_client_id: Option<String>,
}

#[wasm_bindgen]
impl JsStorageHost {
    /// Sets the application's optional default OneDrive client ID.
    ///
    /// # Errors
    ///
    /// Returns `SetupError` if an explicitly supplied ID is blank.
    #[wasm_bindgen(constructor)]
    pub fn new(onedrive_client_id: Option<String>) -> Result<Self, JsValue> {
        if onedrive_client_id
            .as_deref()
            .is_some_and(|id| id.trim().is_empty())
        {
            return Err(js_error(
                "SetupError",
                "application OneDrive client ID must not be blank",
            ));
        }
        Ok(Self { onedrive_client_id })
    }

    /// Reports whether OneDrive can use a default client ID.
    #[wasm_bindgen(js_name = hasDefaultOneDriveClientId)]
    pub fn has_default_one_drive_client_id(&self) -> bool {
        self.onedrive_client_id.is_some()
            || OneDriveStorage::has_default_client_id()
    }

    /// Creates a connector from tagged storage JSON and a stable record identity.
    ///
    /// # Errors
    ///
    /// Returns `SetupError` if configuration or identity is missing or invalid.
    #[wasm_bindgen(js_name = createConnector)]
    pub fn create_connector(
        &self,
        config_json: &str,
        identity: String,
    ) -> Result<JsStorageConnector, JsValue> {
        let config: Box<dyn StorageConfig> = serde_json::from_str(config_json)
            .map_err(|_| authorization_error(AuthorizationError::Setup))?;
        if identity.is_empty() || identity.len() > 256 {
            return Err(authorization_error(AuthorizationError::Setup));
        }
        let storage_key =
            JsValue::from_str(&format!("anymount.storage.redirect:{identity}"));
        let connector = match self.onedrive_client_id.as_deref() {
            Some(id) => OneDriveStorage::create_connector_with_default(
                config.as_ref(),
                identity,
                id,
            ),
            None => config.create_connector(identity),
        }
        .map_err(connector_setup_error)?;
        Ok(JsStorageConnector::with_connector(connector, storage_key))
    }
}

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
    /// Lists the storage kinds registered for discovery in this build.
    ///
    /// Entries include the config kind and typed public setup fields.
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

#[cfg(test)]
mod tests {
    use super::JsStorageHost;
    use crate::{
        domain::{Config, ConnectStorageError, MountConfig, MountError},
        drivers::browser::BrowserDriverApi,
        test_utils::{
            mock_directory_handle_store, mocks::FakeBrowserDirectoryHandle,
        },
    };
    use js_sys::{Array, Function, Reflect};
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_test::wasm_bindgen_test;

    const REDIRECT: &str = "https://host.example/callback";
    const ONEDRIVE_CONFIG: &str = r#"{"type":"onedrive"}"#;

    fn install_browser_globals() -> (Function, Array, Array, JsValue) {
        let fixture: Array = Function::new_with_args(
            "directory",
            r#"
        const names = [
            'Window', 'location', 'history', 'sessionStorage', 'fetch', 'showDirectoryPicker'
        ];
        const saved = names.map(name => Object.getOwnPropertyDescriptor(globalThis, name));
        const entries = new Map();
        const requests = [];
        const picks = [];
        let note;
        const parent = {
            kind: 'directory',
            async queryPermission() { return 'granted'; },
            async getDirectoryHandle(name) {
                if (name !== 'folder') throw new DOMException('missing', 'NotFoundError');
                return directory;
            }
        };
        const location = { href: 'https://host.example/' };
        const storage = {
            getItem(key) { return entries.get(key) ?? null; },
            setItem(key, value) {
                if (this.failWrites) throw new Error('test storage denied');
                entries.set(key, value);
            },
            removeItem(key) { entries.delete(key); }
        };
        const fetch = async request => {
            const url = new URL(request.url);
            requests.push(url.pathname);
            if (url.hostname === 'login.microsoftonline.com' && url.pathname.endsWith('/token')) {
                if (location.href !== 'https://host.example/callback' || entries.size !== 0) {
                    throw new Error('callback not cleared before exchange');
                }
                if (new URLSearchParams(await request.text()).get('client_id') !== 'test-client') {
                    throw new Error('token exchange did not use the host client ID');
                }
                return Response.json({ access_token: 'test-access', token_type: 'Bearer', expires_in: 3600 });
            }
            if (url.hostname === 'graph.microsoft.com') {
                if (url.pathname.endsWith('/anymount-note.txt:/content') && request.method === 'PUT') {
                    note = await request.text();
                    return Response.json({}, { status: 201 });
                }
                if (url.pathname.endsWith('/anymount-note.txt:')) {
                    if (note === undefined) return Response.json({}, { status: 404 });
                    return Response.json({ '@microsoft.graph.downloadUrl': 'https://download.example/note' });
                }
                if (url.pathname.endsWith('/missing-download.dat:')) {
                    return Response.json({ '@microsoft.graph.downloadUrl': 'https://download.example/missing' });
                }
                return Response.json({ '@microsoft.graph.downloadUrl': 'https://download.example/fixture' });
            }
            if (request.url === 'https://download.example/missing') {
                return new Response(null, { status: 404 });
            }
            if (request.url === 'https://download.example/note') {
                const bytes = new TextEncoder().encode(note);
                return new Response(bytes, {
                    status: 206, headers: { 'Content-Range': `bytes 0-${bytes.length - 1}/${bytes.length}` }
                });
            }
            if (request.url === 'https://download.example/fixture') {
                const bytes = new Uint8Array([97, 98, 99]);
                const range = request.headers.get('range');
                if (range === 'bytes=0-65535') return new Response(bytes, { status: 206 });
                if (range === null) return new Response(bytes);
            }
            throw new Error('unexpected protocol request');
        };
        Object.defineProperties(globalThis, {
            Window: { configurable: true, value: Object },
            location: { configurable: true, value: location },
            history: { configurable: true, value: {
                state: {},
                replaceState(_state, _title, url) {
                    if (this.failReplace) throw new Error('test history denied');
                    location.href = url;
                }
            } },
            sessionStorage: { configurable: true, value: storage },
            fetch: { configurable: true, value: fetch },
            showDirectoryPicker: { configurable: true, value: async () => {
                picks.push(true);
                return parent;
            } }
        });
        const restore = () => names.forEach((name, i) => {
            if (saved[i]) Object.defineProperty(globalThis, name, saved[i]);
            else delete globalThis[name];
        });
        return [restore, requests, picks, parent];
        "#,
        )
        .call1(&JsValue::UNDEFINED, &FakeBrowserDirectoryHandle::default().into())
        .expect("install browser globals")
        .unchecked_into();
        (
            fixture.get(0).unchecked_into(),
            fixture.get(1).unchecked_into(),
            fixture.get(2).unchecked_into(),
            fixture.get(3),
        )
    }

    fn global(name: &str) -> JsValue {
        Reflect::get(&js_sys::global(), &name.into()).expect("browser global")
    }

    fn callback(authorization_url: &str) -> String {
        let url =
            url::Url::parse(authorization_url).expect("authorization URL");
        let state = url
            .query_pairs()
            .find(|(key, _)| key == "state")
            .expect("authorization state")
            .1;
        let mut callback = url::Url::parse(REDIRECT).expect("callback URL");
        callback
            .query_pairs_mut()
            .append_pair("state", &state)
            .append_pair("code", "test-code");
        callback.into()
    }

    fn navigate_to_callback(url: &str) {
        assert!(
            Reflect::set(&global("location"), &"href".into(), &url.into())
                .expect("navigate to callback")
        );
    }

    fn error_name(value: JsValue) -> String {
        value.unchecked_into::<js_sys::Error>().name().into()
    }

    fn assert_setup_error(value: JsValue, detail: &str) {
        let error = value.unchecked_into::<js_sys::Error>();
        assert_eq!(String::from(error.name()), "SetupError");
        assert!(String::from(error.message()).contains(detail));
    }

    #[wasm_bindgen_test]
    fn host_reports_onedrive_client_id_setup_errors() {
        assert_setup_error(
            JsStorageHost::new(Some(" ".into())).expect_err("blank default"),
            "application OneDrive client ID must not be blank",
        );
        let host =
            JsStorageHost::new(Some("test-client".into())).expect("host");
        assert!(host.has_default_one_drive_client_id());
        assert_setup_error(
            host.create_connector(
                r#"{"type":"onedrive","client_id":" "}"#,
                "test-record".into(),
            )
            .expect_err(
                "blank override must not fall back to the host default",
            ),
            "storage.client_id must not be blank",
        );
    }

    #[wasm_bindgen_test]
    async fn host_uses_the_compiled_onedrive_default_when_configured() {
        let host =
            JsStorageHost::new(None).expect("host without deployment ID");
        let connector =
            host.create_connector(ONEDRIVE_CONFIG, "compiled-default".into());
        match option_env!("ANYMOUNT_DEFAULT_ONEDRIVE_CLIENT_ID") {
            Some(id) if !id.trim().is_empty() => {
                assert!(host.has_default_one_drive_client_id());
                let (restore, requests, _, _) = install_browser_globals();
                let redirect = connector
                    .expect("connector with compiled default")
                    .begin_redirect(REDIRECT)
                    .await
                    .expect("prepare redirect without a deployment ID");
                assert!(
                    url::Url::parse(&redirect)
                        .expect("authorization URL")
                        .query_pairs()
                        .any(|(key, value)| key == "client_id" && value == id)
                );
                assert_eq!(requests.length(), 0);
                restore
                    .call0(&JsValue::UNDEFINED)
                    .expect("restore browser globals");
            }
            configured => {
                assert!(!host.has_default_one_drive_client_id());
                let detail = if configured.is_some() {
                    "ANYMOUNT_DEFAULT_ONEDRIVE_CLIENT_ID must not be blank"
                } else {
                    "set storage.client_id"
                };
                assert_setup_error(
                    connector.expect_err("no usable OneDrive client ID"),
                    detail,
                );
            }
        }
    }

    #[wasm_bindgen_test]
    async fn fresh_page_signs_in_once_and_reads_onedrive() {
        let (restore, requests, picks, directory) = install_browser_globals();
        let host =
            JsStorageHost::new(Some("test-client".into())).expect("host");
        assert_eq!(
            error_name(
                host.create_connector(
                    r#"{"client_id":"test-client"}"#,
                    "test-record".into()
                )
                .expect_err("missing storage tag"),
            ),
            "SetupError"
        );
        let api = || {
            host.create_connector(ONEDRIVE_CONFIG, "test-record".into())
                .expect("valid config")
        };
        let page = api();
        assert_eq!(
            error_name(page.connect().await.err().expect("sign-in required")),
            "SignInRequiredError"
        );
        assert!(
            page.begin_redirect("https://other.example/callback")
                .await
                .is_err()
        );
        assert!(
            Reflect::set(
                &global("sessionStorage"),
                &"failWrites".into(),
                &true.into()
            )
            .expect("deny session storage")
        );
        assert!(page.begin_redirect(REDIRECT).await.is_err());
        assert!(api().complete_redirect().await.is_err());
        assert!(
            Reflect::set(
                &global("sessionStorage"),
                &"failWrites".into(),
                &false.into()
            )
            .expect("enable session storage")
        );

        let failed =
            page.begin_redirect(REDIRECT).await.expect("begin redirect");
        navigate_to_callback(&callback(&failed));
        let history = global("history");
        assert!(
            Reflect::set(&history, &"failReplace".into(), &true.into())
                .expect("deny cleanup")
        );
        assert_eq!(
            error_name(
                page.complete_redirect()
                    .await
                    .expect_err("history cleanup failed")
            ),
            "SetupError"
        );
        assert!(
            Reflect::set(&history, &"failReplace".into(), &false.into())
                .expect("allow cleanup")
        );
        assert_eq!(
            error_name(
                api()
                    .complete_redirect()
                    .await
                    .expect_err("failed attempt was discarded")
            ),
            "InvalidCallbackError"
        );
        assert_eq!(requests.length(), 0);

        let stale =
            page.begin_redirect(REDIRECT).await.expect("first redirect");
        let current = page
            .begin_redirect(REDIRECT)
            .await
            .expect("second redirect");
        assert!(
            url::Url::parse(&current)
                .expect("authorization URL")
                .query_pairs()
                .any(
                    |(key, value)| key == "client_id" && value == "test-client"
                )
        );
        drop(page);

        let page = JsStorageHost::new(Some("test-client".into()))
            .expect("fresh host")
            .create_connector(ONEDRIVE_CONFIG, "test-record".into())
            .expect("fresh connector");
        navigate_to_callback(&callback(&stale));
        assert_eq!(
            error_name(
                page.complete_redirect().await.expect_err("stale callback")
            ),
            "InvalidCallbackError"
        );
        assert_eq!(requests.length(), 0);

        let current_callback = callback(&current);
        navigate_to_callback(&current_callback);
        let conflicting_page = JsStorageHost::new(Some("other-client".into()))
            .expect("other host")
            .create_connector(ONEDRIVE_CONFIG, "test-record".into())
            .expect("connector with other client ID");
        assert_eq!(
            error_name(
                conflicting_page
                    .complete_redirect()
                    .await
                    .expect_err("callback belongs to a different client ID"),
            ),
            "InvalidCallbackError"
        );
        assert_eq!(requests.length(), 0);

        page.complete_redirect().await.expect("matching callback");
        assert!(page.begin_redirect(REDIRECT).await.is_err());
        let driver = BrowserDriverApi::new();
        driver
            .mount_workspace("drive".into(), "drive".into(), &page)
            .await
            .expect("open and mount OneDrive");
        assert!(driver.is_connected("drive".into()).expect("drive status"));
        drop(page);
        navigate_to_callback(&current_callback);
        assert!(api().complete_redirect().await.is_err());
        assert_eq!(requests.length(), 1);

        assert_eq!(
            driver
                .read_text("drive".into(), "bytes.dat".into())
                .await
                .expect("read mounted text"),
            "abc"
        );
        assert_eq!(requests.length(), 4);
        assert_eq!(
            error_name(
                driver
                    .read_text("drive".into(), "missing-download.dat".into())
                    .await
                    .expect_err("download failed after the file was found")
            ),
            "Error"
        );

        let note = || "anymount-note.txt".to_owned();
        assert_eq!(
            error_name(
                driver
                    .read_text("drive".into(), note())
                    .await
                    .expect_err("new note")
            ),
            "NotFoundError"
        );
        driver
            .write_text("drive".into(), note(), "cloud note".into())
            .await
            .expect("save OneDrive note");

        let (restore_directory_store, handles) = mock_directory_handle_store();
        let local_config = r#"{"type":"local","path":"root:123e4567-e89b-42d3-a456-426614174000/folder"}"#;
        let local_host =
            JsStorageHost::new(None).expect("host without a default");
        for identity in [String::new(), "a".repeat(257)] {
            assert_eq!(
                error_name(
                    local_host
                        .create_connector(local_config, identity)
                        .expect_err("invalid identity"),
                ),
                "SetupError"
            );
        }
        let local = |identity: &str| {
            local_host
                .create_connector(local_config, identity.into())
                .expect("local storage config")
        };
        let config = Config {
            driver: None,
            mount: MountConfig {
                name: "local".into(),
                path: "local".into(),
                storage: serde_json::from_str(local_config)
                    .expect("registered local storage"),
            },
        };
        let missing = local("local")
            .connect()
            .await
            .err()
            .expect("directory handle required")
            .dyn_into::<js_sys::Error>()
            .expect("JavaScript error");
        assert_eq!(String::from(missing.name()), "SetupError");
        assert_eq!(
            String::from(missing.message()),
            "missing input for local storage: directory handle"
        );
        assert!(matches!(
            crate::mount(&config).await,
            Err(crate::MountError::CannotMount(
                MountError::CannotConnectStorage(
                    ConnectStorageError::MissingInput {
                        kind: "local",
                        input: "directory handle",
                    }
                )
            ))
        ));
        assert_eq!(picks.length(), 0);

        let first = local("local");
        assert_eq!(
            error_name(
                first
                    .begin_redirect(REDIRECT)
                    .await
                    .expect_err("no redirect")
            ),
            "NotSupportedError"
        );
        assert_eq!(
            error_name(
                first.complete_redirect().await.expect_err("no redirect")
            ),
            "NotSupportedError"
        );
        assert_eq!(picks.length(), 0);
        assert_eq!(
            error_name(
                driver
                    .mount_workspace(
                        "drive".into(),
                        "drive".into(),
                        &local_host.create_connector(
                            r#"{"type":"local","path":"/unavailable/folder"}"#,
                            "unavailable".into(),
                        )
                        .expect("local config")
                    )
                    .await
                    .expect_err("saved handle read failed")
            ),
            "StorageConnectionError"
        );
        assert!(driver.is_connected("drive".into()).expect("original drive"));
        handles.set(
            &JsValue::from_str("123e4567-e89b-42d3-a456-426614174000"),
            &directory,
        );
        driver
            .mount_workspace("local".into(), "local".into(), &first)
            .await
            .expect("open selected directory");
        driver
            .write_text("local".into(), note(), "local note".into())
            .await
            .expect("save local note");
        assert_eq!(
            driver
                .read_text("local".into(), note())
                .await
                .expect("read local note"),
            "local note"
        );
        assert_eq!(
            driver
                .read_text("drive".into(), note())
                .await
                .expect("read OneDrive note"),
            "cloud note"
        );
        drop(first);
        drop(driver);
        let mount = crate::mount(&config)
            .await
            .expect("mount saved directory via generic config");
        mount.connect().await.expect("connect saved directory");

        assert_eq!(
            error_name(
                local_host.create_connector(
                    r#"{"type":"local","path":"root:123e4567-e89b-42d3-a456-426614174001/folder"}"#,
                    "local".into(),
                )
                .expect("other source")
                .connect()
                .await
                .err()
                .expect("different source")
            ),
            "SetupError"
        );
        let restored = local("local");
        let driver = BrowserDriverApi::new();
        assert!(
            driver
                .restore_workspace("local".into(), "local".into(), &restored)
                .await
                .expect("restore workspace from saved directory")
        );
        assert_eq!(
            driver
                .read_text("local".into(), note())
                .await
                .expect("reopen local note"),
            "local note"
        );
        assert_eq!(picks.length(), 0);
        restore_directory_store
            .call0(&JsValue::UNDEFINED)
            .expect("restore IndexedDB global");

        for host in [&host, &local_host] {
            let overridden = host
                .create_connector(
                    r#"{"type":"onedrive","client_id":"override-client"}"#,
                    "override".into(),
                )
                .expect("connector with explicit client ID");
            let redirect = overridden
                .begin_redirect(REDIRECT)
                .await
                .expect("redirect with explicit client ID");
            assert!(
                url::Url::parse(&redirect)
                    .expect("authorization URL")
                    .query_pairs()
                    .any(|(key, value)| key == "client_id"
                        && value == "override-client")
            );
        }
        restore
            .call0(&JsValue::UNDEFINED)
            .expect("restore browser globals");
    }
}

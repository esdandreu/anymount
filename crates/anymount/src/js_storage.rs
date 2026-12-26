mod open_directory_handle;

use crate::domain::{
    Authorization, AuthorizationAttempt, AuthorizationError,
    ConnectStorageError, ReadDirError, ReadFileAtError,
    RedirectAuthorizationFlow, Storage, StorageConfig, StorageConnector,
    StoragePath,
};
use crate::storages::LocalStorage;
use futures::StreamExt;
use js_sys::{Function, Object, Reflect};
use open_directory_handle::open_directory_handle;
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
    directory_identity: Option<JsValue>,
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
        let directory_identity =
            (config.kind() == "browser").then(|| JsValue::from_str(&identity));
        let storage_key =
            JsValue::from_str(&format!("anymount.storage.redirect:{identity}"));
        Ok(Self::with_connector(
            config.create_connector(identity),
            directory_identity,
            storage_key,
        ))
    }

    /// Opens storage without prompting. Browser storage saves an optional
    /// directory handle and reuses it on subsequent opens.
    ///
    /// # Errors
    ///
    /// Returns an error if sign-in is required, the directory handle is
    /// missing or cannot be saved, or the provider cannot open storage.
    pub async fn open(
        &self,
        directory_handle: Option<JsValue>,
    ) -> Result<JsStorage, JsValue> {
        let directory_handle = directory_handle
            .filter(|handle| !handle.is_null() && !handle.is_undefined());
        let storage = if let Some(identity) = &self.directory_identity {
            if let Some(handle) = &directory_handle
                && (!handle.is_object()
                    || Reflect::get(handle, &"kind".into())? != "directory"
                    || !Reflect::get(handle, &"values".into())?.is_function())
            {
                return Err(js_error("SetupError", "expected a directory handle"));
            }
            let handle = open_directory_handle(identity, directory_handle)
                .await
                .map_err(|_| {
                    js_error(
                        "DirectoryHandleStorageError",
                        "could not read or save the directory handle in IndexedDB",
                    )
                })?;
            LocalStorage::connector_from_directory_handle(handle)
                .connect()
                .await
        } else {
            if directory_handle.is_some() {
                return Err(js_error(
                    "SetupError",
                    "directory handles are only supported by browser storage",
                ));
            }
            self.connector.connect().await
        }
        .map_err(|error| match error {
            ConnectStorageError::NotAuthenticated { .. } => {
                authorization_error(AuthorizationError::SignInRequired)
            }
            ConnectStorageError::Failed { .. } => {
                authorization_error(AuthorizationError::Setup)
            }
            ConnectStorageError::MissingInput { .. } => {
                js_error("SetupError", &error.to_string())
            }
        })?;
        Ok(storage.into())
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
        self.open(None).await
    }
}

/// Exposes an opened storage handle to JavaScript.
#[wasm_bindgen]
pub struct JsStorage {
    storage: Box<dyn Storage>,
}

impl From<Box<dyn Storage>> for JsStorage {
    fn from(storage: Box<dyn Storage>) -> Self {
        Self { storage }
    }
}

impl JsStorage {
    /// Takes ownership of the opened storage.
    pub fn into_storage(self) -> Box<dyn Storage> {
        self.storage
    }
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
    fn with_connector(
        connector: Box<dyn StorageConnector>,
        directory_identity: Option<JsValue>,
        storage_key: JsValue,
    ) -> Self {
        Self {
            connector,
            directory_identity,
            continuation: RefCell::new(None),
            redirect_sequence: Cell::new(0),
            storage_key,
        }
    }

    #[cfg(test)]
    pub fn from_test_connector(connector: Box<dyn StorageConnector>) -> Self {
        Self::with_connector(connector, None, JsValue::UNDEFINED)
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
mod tests {
    use super::JsStorageConnector;
    use crate::drivers::browser::BrowserDriverApi;
    use js_sys::{Array, Function, Object, Reflect};
    use serde_json::{Value, json};
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_test::wasm_bindgen_test;

    const REDIRECT: &str = "https://host.example/callback";

    fn install_browser_globals() -> (Function, Array, Array, JsValue) {
        let fixture: Array = Function::new_no_args(
            r#"
        const names = [
            'Window', 'location', 'history', 'sessionStorage', 'fetch', 'showDirectoryPicker', 'indexedDB'
        ];
        const saved = names.map(name => Object.getOwnPropertyDescriptor(globalThis, name));
        const entries = new Map();
        const requests = [];
        const picks = [];
        const directory = {
            kind: 'directory',
            async queryPermission() { return 'granted'; },
            async *values() { yield { name: 'folder', kind: 'directory' }; }
        };
        const handles = new Map();
        let upgraded = false;
        const database = {
            createObjectStore(name) {
                if (name !== 'directory-handles' || upgraded) throw new Error('unexpected upgrade');
                upgraded = true;
            },
            transaction(name, mode) {
                if (name !== 'directory-handles' || !upgraded) throw new Error('missing object store');
                const transaction = { objectStore() {
                    return {
                        get(key) {
                            if (mode !== 'readonly') throw new Error('wrong mode for get');
                            const request = {};
                            queueMicrotask(() => {
                                request.result = handles.get(key);
                                transaction.oncomplete();
                            });
                            return request;
                        },
                        put(value, key) {
                            if (mode !== 'readwrite') throw new Error('wrong mode for put');
                            queueMicrotask(() => {
                                if (key === 'aborted') return transaction.onabort();
                                handles.set(key, value);
                                transaction.oncomplete();
                            });
                            return {};
                        }
                    };
                } };
                return transaction;
            },
            close() {}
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
                return Response.json({ access_token: 'test-access', token_type: 'Bearer', expires_in: 3600 });
            }
            if (url.hostname === 'graph.microsoft.com') {
                if (url.pathname.endsWith('/children')) {
                    return Response.json({value: [{ name: 'bytes.dat', size: 3 }]});
                }
                return Response.json({ '@microsoft.graph.downloadUrl': 'https://download.example/fixture' });
            }
            if (request.url === 'https://download.example/fixture' && request.headers.get('range') === 'bytes=0-2') {
                return new Response(new Uint8Array([0, 1, 255]), {
                    status: 206, headers: { 'Content-Range': 'bytes 0-2/3' }
                });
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
            indexedDB: { configurable: true, value: { open(name, version) {
                if (name !== 'anymount-browser' || version !== 1) throw new Error('unexpected database');
                const request = { result: database };
                queueMicrotask(() => {
                    if (!upgraded) request.onupgradeneeded();
                    request.onsuccess();
                });
                return request;
            } } },
            showDirectoryPicker: { configurable: true, value: async () => {
                picks.push(true);
                return directory;
            } }
        });
        const restore = () => names.forEach((name, i) => {
            if (saved[i]) Object.defineProperty(globalThis, name, saved[i]);
            else delete globalThis[name];
        });
        return [restore, requests, picks, directory];
        "#,
        )
        .call0(&JsValue::UNDEFINED)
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

    #[wasm_bindgen_test]
    async fn fresh_page_signs_in_once_and_reads_onedrive() {
        let (restore, requests, picks, directory) = install_browser_globals();
        assert_eq!(
            error_name(
                JsStorageConnector::new(
                    r#"{"client_id":"test-client"}"#,
                    "test-record".into()
                )
                .expect_err("missing storage tag"),
            ),
            "SetupError"
        );
        let api = || {
            JsStorageConnector::new(
                r#"{"type":"onedrive","client_id":"test-client"}"#,
                "test-record".into(),
            )
            .expect("valid config")
        };
        let page = api();
        assert_eq!(
            error_name(page.open(None).await.expect_err("sign-in required")),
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
        drop(page);

        let page = api();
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
        let storage =
            page.complete_redirect().await.expect("matching callback");
        assert!(page.begin_redirect(REDIRECT).await.is_err());
        let driver = BrowserDriverApi::new();
        driver
            .mount_workspace("drive".into(), "drive".into(), &page, None)
            .await
            .expect("open and mount OneDrive");
        assert!(driver.is_connected("drive".into()).expect("drive status"));
        drop(page);
        navigate_to_callback(&current_callback);
        assert!(api().complete_redirect().await.is_err());
        assert_eq!(requests.length(), 1);

        let listing: Value = serde_json::from_str(
            &storage.read_dir("").await.expect("list root"),
        )
        .expect("entry JSON");
        assert_eq!(
            listing,
            json!([{"name": "bytes.dat", "is_dir": false, "size": 3}])
        );
        assert_eq!(
            storage
                .read_file("bytes.dat", 0, 3)
                .await
                .expect("read bytes"),
            [0, 1, 255]
        );
        assert!(storage.read_file("../bytes.dat", 0, 3).await.is_err());
        assert!(storage.read_file("bytes.dat", 0, 65_537).await.is_err());
        assert!(storage.read_file("bytes.dat", u64::MAX, 1).await.is_err());
        assert_eq!(requests.length(), 4);

        let browser_config = r#"{"type":"browser"}"#;
        for identity in [String::new(), "a".repeat(257)] {
            assert_eq!(
                error_name(
                    JsStorageConnector::new(browser_config, identity)
                        .expect_err("invalid identity"),
                ),
                "SetupError"
            );
        }
        let local = |identity: &str| {
            JsStorageConnector::new(browser_config, identity.into())
                .expect("browser storage config")
        };
        for input in [None, Some(JsValue::NULL), Some(JsValue::UNDEFINED)] {
            let error = local("local")
                .open(input)
                .await
                .expect_err("directory handle required")
                .dyn_into::<js_sys::Error>()
                .expect("JavaScript error");
            assert_eq!(String::from(error.name()), "SetupError");
            assert_eq!(
                String::from(error.message()),
                "missing input for browser storage: directory handle"
            );
        }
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
                api()
                    .open(Some(directory.clone()))
                    .await
                    .expect_err("unexpected handle")
            ),
            "SetupError"
        );
        let aborted = local("aborted");
        assert_eq!(
            error_name(
                driver
                    .mount_workspace(
                        "drive".into(),
                        "drive".into(),
                        &aborted,
                        Some(directory.clone()),
                    )
                    .await
                    .expect_err("transaction aborted")
            ),
            "DirectoryHandleStorageError"
        );
        assert!(driver.is_connected("drive".into()).expect("original drive"));
        assert_eq!(
            error_name(
                aborted.open(None).await.expect_err("no committed handle")
            ),
            "SetupError"
        );
        driver
            .mount_workspace(
                "local".into(),
                "local".into(),
                &first,
                Some(directory),
            )
            .await
            .expect("open selected directory");
        drop(first);
        drop(driver);

        assert_eq!(
            error_name(
                local("other")
                    .open(None)
                    .await
                    .expect_err("different identity")
            ),
            "SetupError"
        );
        let restored = local("local");
        assert!(
            BrowserDriverApi::new()
                .restore_workspace("local".into(), "local".into(), &restored)
                .await
                .expect("restore workspace from saved directory")
        );
        assert_eq!(
            error_name(
                restored
                    .open(Some(Object::new().into()))
                    .await
                    .expect_err("invalid replacement")
            ),
            "SetupError"
        );
        let storage =
            restored.open(None).await.expect("restore saved directory");
        drop(restored);
        let (first, second) =
            futures::join!(storage.read_dir(""), storage.read_dir(""));
        let expected =
            json!([{"name": "folder", "is_dir": true, "size": null}]);
        for listing in [first, second] {
            let listing: Value =
                serde_json::from_str(&listing.expect("list local root"))
                    .expect("entry JSON");
            assert_eq!(listing, expected);
        }
        assert_eq!(picks.length(), 0);
        restore
            .call0(&JsValue::UNDEFINED)
            .expect("restore browser globals");
    }
}

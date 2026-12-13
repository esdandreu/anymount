use crate::domain::{
    Authorization, AuthorizationAttempt, AuthorizationError, CredentialUpdate,
    DirStream, ReadDirError, ReadFileAtError, RedirectAuthorizationFlow,
    Storage, StoragePath,
};
use crate::storages::onedrive::{
    OneDriveConfig, OneDriveConnector, OneDriveStorage,
};
use futures::{
    StreamExt,
    channel::oneshot,
    future::{Either, select},
    io::AsyncWrite,
};
use gloo_timers::future::TimeoutFuture;
use js_sys::{Function, Promise};
use serde_json::{Value, json};
use std::cell::{Cell, OnceCell, RefCell};
use std::fmt;
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use wasm_bindgen::{JsValue, prelude::wasm_bindgen};
use wasm_bindgen_futures::JsFuture;

#[wasm_bindgen]
pub struct OneDriveBrowserApi {
    connector: OneDriveConnector,
    saves: Rc<BrowserSaveOwner>,
    opened: Cell<bool>,
    storage: RefCell<Option<OneDriveStorage>>,
    reads: Rc<BrowserReads>,
    continuation: RefCell<Option<String>>,
    device_attempt: RefCell<Option<String>>,
    observed_continuation: RefCell<Option<String>>,
    active_attempt: Cell<Option<AuthorizationAttempt>>,
    attempt_scope: oauth2::CsrfToken,
    redirect_begin_version: Cell<u64>,
    temporary_storage: JsValue,
}

impl fmt::Debug for OneDriveBrowserApi {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OneDriveBrowserApi")
            .field("connected", &self.storage.borrow().is_some())
            .finish_non_exhaustive()
    }
}

#[wasm_bindgen]
impl OneDriveBrowserApi {
    /// Creates a connector from configuration JSON and a stable host identity.
    ///
    /// Reuse this instance for one saved record; do not create concurrent
    /// owners of that record in other tabs or application instances.
    ///
    /// # Errors
    ///
    /// Returns `SetupError` for invalid configuration or binding.
    #[wasm_bindgen(constructor)]
    pub fn new(config_json: &str, identity: String) -> Result<Self, JsValue> {
        let config: OneDriveConfig = serde_json::from_str(config_json)
            .map_err(|_| authorization_error(AuthorizationError::Setup))?;
        if identity.is_empty()
            || identity.len() > 256
            || !config
                .client_id
                .as_deref()
                .is_some_and(|id| !id.trim().is_empty())
        {
            return Err(authorization_error(AuthorizationError::Setup));
        }
        let connector = config
            .into_connector(identity)
            .map_err(authorization_error)?;
        Ok(Self::from_connector(connector))
    }

    /// Begins PKCE authorization without navigating or opening UI.
    ///
    /// Saves a sensitive, bounded continuation in this tab's sessionStorage
    /// before returning the URL. Navigate only after this succeeds.
    /// Storage failure prevents the redirect from being issued.
    #[wasm_bindgen(js_name = beginRedirect)]
    pub async fn begin_redirect(
        &self,
        redirect_uri: &str,
    ) -> Result<String, JsValue> {
        let origin = validate_redirect_origin(redirect_uri)?;
        let version = self.redirect_begin_version.get().wrapping_add(1);
        self.redirect_begin_version.set(version);
        self.connector.settle_renewal().await;
        if self.redirect_begin_version.get() != version {
            return Err(authorization_error(AuthorizationError::Cancelled));
        }
        let generation = self.connector.status().generation;
        if generation != self.saves.state.saved_generation() {
            return Err(host_save_error(HostSaveError));
        }
        if self.load_continuation()? != *self.observed_continuation.borrow() {
            return Err(authorization_error(AuthorizationError::Cancelled));
        }
        self.remove_continuation()?;
        self.continuation.borrow_mut().take();
        self.device_attempt.borrow_mut().take();
        self.observed_continuation.borrow_mut().take();
        self.active_attempt.set(None);
        let redirect = self
            .connector
            .begin_redirect_same_origin(redirect_uri, &origin)
            .await
            .map_err(authorization_error)?;
        if self.redirect_begin_version.get() != version {
            self.connector.cancel(redirect.attempt);
            return Err(authorization_error(AuthorizationError::Cancelled));
        }
        if self.connector.status().generation != generation {
            self.connector.cancel(redirect.attempt);
            return Err(host_save_error(HostSaveError));
        }
        if self.load_continuation()?.is_some() {
            self.connector.cancel(redirect.attempt);
            return Err(authorization_error(AuthorizationError::Cancelled));
        }
        if let Err(error) = self.store_continuation(&redirect.continuation) {
            self.connector.cancel(redirect.attempt);
            return Err(error);
        }
        *self.continuation.borrow_mut() = Some(redirect.continuation);
        *self.observed_continuation.borrow_mut() =
            self.continuation.borrow().clone();
        if self.connector.status().generation != generation {
            self.remove_owned_continuation()?;
            self.continuation.borrow_mut().take();
            self.observed_continuation.borrow_mut().take();
            self.connector.cancel(redirect.attempt);
            return Err(host_save_error(HostSaveError));
        }
        self.active_attempt.set(Some(redirect.attempt));
        encode(json!({
            "attempt": self.attempt_handle(redirect.attempt),
            "authorization_url": redirect.authorization_url,
            "expires_at": redirect.expires_at,
        }))
    }

    /// Restores a redirect continuation and returns its attempt handle.
    ///
    /// # Errors
    ///
    /// Rejects expired, mismatched, or invalid continuation records.
    #[wasm_bindgen(js_name = resumeRedirect)]
    pub fn resume_redirect(&self) -> Result<String, JsValue> {
        let continuation = self.load_continuation()?.ok_or_else(|| {
            authorization_error(AuthorizationError::InvalidCallback)
        })?;
        if self.observed_continuation.borrow().as_ref() != Some(&continuation) {
            return Err(authorization_error(
                AuthorizationError::InvalidCallback,
            ));
        }
        let attempt = self
            .connector
            .resume_redirect(&continuation)
            .map_err(authorization_error)?;
        self.invalidate_redirect_begin();
        *self.continuation.borrow_mut() = Some(continuation);
        *self.observed_continuation.borrow_mut() =
            self.continuation.borrow().clone();
        self.active_attempt.set(Some(attempt));
        Ok(self.attempt_handle(attempt))
    }

    /// Consumes a matching callback and activates its credentials immediately.
    ///
    /// A mismatched callback leaves the current continuation untouched.
    /// After validation the continuation is removed, even if exchange fails.
    #[wasm_bindgen(js_name = completeRedirect)]
    pub async fn complete_redirect(
        &self,
        callback: &str,
    ) -> Result<(), JsValue> {
        let attempt = self.active_attempt.get();
        self.connector
            .validate_redirect_callback(callback)
            .map_err(authorization_error)?;
        let owned = self.continuation.borrow().clone();
        if owned.is_none() || self.load_continuation()? != owned {
            return Err(authorization_error(
                AuthorizationError::InvalidCallback,
            ));
        }
        clear_callback_url(callback)?;
        self.invalidate_redirect_begin();
        if self.load_continuation()? != owned {
            return Err(authorization_error(
                AuthorizationError::InvalidCallback,
            ));
        }
        let exchange = RedirectAuthorizationFlow::claim_redirect(
            &self.connector,
            callback,
        )
        .map_err(authorization_error)?;
        self.remove_continuation()?;
        self.continuation.borrow_mut().take();
        self.observed_continuation.borrow_mut().take();
        let result = exchange.await;
        if self.active_attempt.get() == attempt {
            self.active_attempt.set(None);
        }
        result.map_err(authorization_error)
    }

    /// Allows a completed temporary renewal failure to be retried explicitly.
    ///
    /// A lost response may have rotated credentials; this never retries an
    /// unusable grant or an exchange that is still running.
    #[wasm_bindgen(js_name = retryRenewal)]
    pub fn retry_renewal(&self) -> bool {
        self.connector.retry_renewal()
    }

    /// Returns device instructions to show only to the signing-in user.
    ///
    /// The provider must allow device authorization from this browser origin.
    #[wasm_bindgen(js_name = beginDevice)]
    pub async fn begin_device(&self) -> Result<String, JsValue> {
        self.invalidate_redirect_begin();
        if self.load_continuation()? != *self.observed_continuation.borrow() {
            return Err(authorization_error(AuthorizationError::Cancelled));
        }
        let attempt =
            format!("device:{}", oauth2::CsrfToken::new_random().secret());
        self.store_continuation(&attempt)?;
        self.continuation.borrow_mut().take();
        *self.device_attempt.borrow_mut() = Some(attempt.clone());
        *self.observed_continuation.borrow_mut() = Some(attempt.clone());
        self.active_attempt.set(None);
        let result = self.connector.begin_device().await;
        if self.observed_continuation.borrow().as_ref() != Some(&attempt)
            || self.load_continuation()?.as_ref() != Some(&attempt)
        {
            if let Ok(device) = result {
                self.connector.cancel(device.attempt);
            }
            return Err(authorization_error(AuthorizationError::Cancelled));
        }
        let device = match result {
            Ok(device) => device,
            Err(error) => {
                self.remove_continuation()?;
                self.device_attempt.borrow_mut().take();
                self.observed_continuation.borrow_mut().take();
                return Err(authorization_error(error));
            }
        };
        self.active_attempt.set(Some(device.attempt));
        encode(json!({
            "attempt": self.attempt_handle(device.attempt),
            "verification_uri": device.verification_uri,
            "user_code": device.user_code,
            "verification_uri_complete": device.verification_uri_complete,
            "expires_at": device.expires_at,
        }))
    }

    #[wasm_bindgen(js_name = pollDevice)]
    pub async fn poll_device(&self, attempt: &str) -> Result<(), JsValue> {
        let Some(id) = self.owned_attempt(attempt) else {
            return Err(authorization_error(AuthorizationError::Cancelled));
        };
        let attempt =
            self.device_attempt.borrow().clone().ok_or_else(|| {
                authorization_error(AuthorizationError::InvalidCallback)
            })?;
        if self.load_continuation()?.as_ref() != Some(&attempt) {
            self.connector.cancel(id);
            return Err(authorization_error(AuthorizationError::Cancelled));
        }
        let storage_error = RefCell::new(None);
        let consumed = Cell::new(false);
        let result = self
            .connector
            .poll_device_guarded(
                id,
                || {
                    self.load_continuation()
                        .map_err(|error| {
                            *storage_error.borrow_mut() = Some(error);
                            AuthorizationError::Cancelled
                        })
                        .and_then(|current| {
                            if current.as_ref() == Some(&attempt) {
                                Ok(())
                            } else {
                                Err(AuthorizationError::Cancelled)
                            }
                        })
                },
                || {
                    let ownership = match self.load_continuation() {
                        Ok(Some(current)) if current == attempt => {
                            self.remove_continuation()
                        }
                        Ok(_) => return Err(AuthorizationError::Cancelled),
                        Err(error) => Err(error),
                    };
                    ownership.map(|()| consumed.set(true)).map_err(|error| {
                        *storage_error.borrow_mut() = Some(error);
                        AuthorizationError::Cancelled
                    })
                },
            )
            .await;
        if let Some(error) = storage_error.into_inner() {
            return Err(error);
        }
        if consumed.get() {
            self.active_attempt.set(None);
            self.device_attempt.borrow_mut().take();
            self.observed_continuation.borrow_mut().take();
        }
        result.map_err(authorization_error)
    }

    /// Cancels the specified sign-in attempt without revoking usable credentials.
    pub fn cancel(&self, attempt: &str) -> Result<(), JsValue> {
        let Some(attempt) = self.owned_attempt(attempt) else {
            return Ok(());
        };
        self.invalidate_redirect_begin();
        let observed = self.observed_continuation.borrow().clone();
        if observed.is_some() && self.load_continuation()? == observed {
            self.remove_continuation()?;
        }
        self.continuation.borrow_mut().take();
        self.device_attempt.borrow_mut().take();
        self.observed_continuation.borrow_mut().take();
        self.active_attempt.set(None);
        self.connector.cancel(attempt);
        Ok(())
    }

    /// Connects without prompting or waiting for the host writer.
    ///
    /// # Errors
    ///
    /// Returns `SignInRequiredError` if no credentials are available, or
    /// `SetupError` if the provider configuration cannot connect.
    pub fn connect(&self) -> Result<(), JsValue> {
        *self.storage.borrow_mut() = Some(self.open_storage()?);
        Ok(())
    }

    /// Stops admitting direct reads without cancelling authorization or saves.
    ///
    /// Call `flushPending` to drain reads and await durable persistence with
    /// a registered writer.
    pub fn disconnect(&self) {
        self.storage.borrow_mut().take();
    }

    /// Lists a storage-relative directory as JSON entry records.
    #[wasm_bindgen(js_name = readDir)]
    pub async fn read_dir(&self, path: &str) -> Result<String, JsValue> {
        let storage = self.connected_storage()?;
        let path = storage_path(path)?;
        let _read = self.reads.begin(&self.saves);
        let mut stream =
            storage.read_dir(path).await.map_err(read_dir_error)?;
        let mut entries = Vec::new();
        while let Some(entry) = stream.next().await {
            let entry = entry.map_err(read_dir_error)?;
            entries.push(json!({
                "name": entry.file_name(),
                "is_dir": entry.is_dir(),
                "size": entry.size(),
            }));
        }
        encode(Value::Array(entries))
    }

    /// Reads a bounded binary range, returning a JavaScript Uint8Array.
    ///
    /// `offset` is a JavaScript bigint. Request at most 65,536 bytes per call;
    /// a short result indicates the end of the file.
    #[wasm_bindgen(js_name = readFile)]
    pub async fn read_file(
        &self,
        path: &str,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, JsValue> {
        let storage = self.connected_storage()?;
        let path = storage_path(path)?;
        if u64::from(length) > crate::domain::MAX_READ_FILE_AT_RANGE_SIZE as u64
        {
            return Err(js_error("RangeError", "file range is too large"));
        }
        let end = offset
            .checked_add(u64::from(length))
            .ok_or_else(|| js_error("RangeError", "invalid file range"))?;
        let _read = self.reads.begin(&self.saves);
        let mut writer = Vec::with_capacity(length as usize);
        storage
            .read_file_at(path, &mut writer, offset..end)
            .await
            .map_err(read_file_error)?;
        Ok(writer)
    }

    /// Returns the latest unsaved credential snapshot JSON, or no value.
    ///
    /// Contains secrets. Use `flushPending` with a registered writer, or
    /// `savePending` for an explicit write.
    ///
    /// # Errors
    ///
    /// Returns `HostSaveError` if the snapshot cannot be serialized.
    #[wasm_bindgen(js_name = pendingUpdate)]
    pub fn pending_update(&self) -> Result<Option<String>, JsValue> {
        self.saves
            .state
            .snapshot()
            .map(|update| {
                update_json(self.connector.identity(), &update)
                    .map_err(host_save_error)
            })
            .transpose()
    }

    #[wasm_bindgen(js_name = saveStatus)]
    pub fn save_status(&self) -> Result<String, JsValue> {
        let generation = self.connector.status().generation;
        let saves = &self.saves.state;
        let value = if saves.committed.get() == Some(generation) {
            json!({"state": "saved", "generation": generation})
        } else if saves.failed.get() == Some(generation) {
            json!({"state": "failed", "generation": generation})
        } else if generation > saves.initial_generation {
            json!({"state": "pending", "generation": generation})
        } else {
            json!({"state": "clean"})
        };
        encode(value)
    }

    /// Registers the durable writer for this saved OneDrive record.
    ///
    /// Register once before connecting or mounting. The callback receives
    /// secret JSON `{identity, generation, storage_type, fields}`. Verify the
    /// record identity and storage type before applying each `{path, value}`.
    /// An omitted `value` removes the field. Resolve only after the write
    /// succeeds. Writes are serialized and failed updates are retried.
    ///
    /// # Errors
    ///
    /// Returns `HostSaveError` if already connected, already registered, or
    /// an explicit save is in progress.
    #[wasm_bindgen(js_name = setSaveCallback)]
    pub fn set_save_callback(&self, callback: Function) -> Result<(), JsValue> {
        if self.opened.get() {
            return Err(host_save_error(HostSaveError));
        }
        let saves = Rc::clone(&self.saves.state);
        let writer = saves
            .writer
            .try_lock()
            .ok_or_else(|| host_save_error(HostSaveError))?;
        saves
            .callback
            .set(callback)
            .map_err(|_| host_save_error(HostSaveError))?;
        let (stop, stopped) = oneshot::channel();
        self.saves.stop.set(stop).ok().expect("unregistered writer");
        drop(writer);
        wasm_bindgen_futures::spawn_local(async move {
            saves.watch(stopped).await;
        });
        Ok(())
    }

    /// Drains direct reads and saves through the registered writer.
    ///
    /// Disconnect first to prevent new direct reads during shutdown.
    /// A failed write remains pending for retry.
    ///
    /// # Errors
    ///
    /// Returns `HostSaveError` if no writer is registered or the write fails.
    #[wasm_bindgen(js_name = flushPending)]
    pub async fn flush_pending(&self) -> Result<(), JsValue> {
        self.saves.state.flush(&self.reads).await
    }

    /// Saves pending configuration through a host-owned promise callback.
    ///
    /// The callback receives the same JSON as `setSaveCallback`. If a writer
    /// is registered, use `flushPending` or pass that same callback.
    /// Writes continue even if the caller stops awaiting them.
    ///
    /// # Errors
    ///
    /// Returns `HostSaveError` for a different registered callback, callback
    /// throws, promise rejection, or encoding failure. Callback rejection
    /// details are deliberately not exposed.
    #[wasm_bindgen(js_name = savePending)]
    pub async fn save_pending(
        &self,
        callback: Function,
    ) -> Result<(), JsValue> {
        self.saves.state.save_detached(callback).await
    }
}

impl OneDriveBrowserApi {
    fn from_connector(connector: OneDriveConnector) -> Self {
        let initial_generation = connector.status().generation;
        let api = Self {
            saves: Rc::new(BrowserSaveOwner {
                state: Rc::new(BrowserSaves {
                    connector: connector.clone(),
                    initial_generation,
                    committed: Cell::new(None),
                    failed: Cell::new(None),
                    callback: OnceCell::new(),
                    writer: futures::lock::Mutex::new(()),
                }),
                stop: OnceCell::new(),
            }),
            connector,
            opened: Cell::new(false),
            storage: RefCell::new(None),
            reads: Rc::new(BrowserReads::default()),
            continuation: RefCell::new(None),
            device_attempt: RefCell::new(None),
            observed_continuation: RefCell::new(None),
            active_attempt: Cell::new(None),
            attempt_scope: oauth2::CsrfToken::new_random(),
            redirect_begin_version: Cell::new(0),
            temporary_storage: js_sys::Reflect::get(
                &js_sys::global(),
                &JsValue::from_str("sessionStorage"),
            )
            .unwrap_or(JsValue::UNDEFINED),
        };
        *api.observed_continuation.borrow_mut() =
            api.load_continuation().ok().flatten();
        api
    }

    pub(in crate::drivers::browser) fn open_mount(
        &self,
    ) -> Result<MountedOneDrive, JsValue> {
        if self.saves.state.callback.get().is_none() {
            return Err(host_save_error(HostSaveError));
        }
        Ok(MountedOneDrive {
            storage: self.open_storage()?,
            saves: Rc::clone(&self.saves),
            reads: Rc::new(BrowserReads::default()),
        })
    }

    fn open_storage(&self) -> Result<OneDriveStorage, JsValue> {
        let storage =
            self.connector.connect().map_err(|error| match error {
                crate::domain::ConnectStorageError::NotAuthenticated {
                    ..
                } => authorization_error(AuthorizationError::SignInRequired),
                _ => authorization_error(AuthorizationError::Setup),
            })?;
        self.opened.set(true);
        Ok(storage)
    }

    fn storage_key(&self) -> String {
        format!("anymount.onedrive.redirect:{}", self.connector.identity())
    }

    fn storage_call(
        &self,
        name: &str,
        arguments: &[JsValue],
    ) -> Result<JsValue, JsValue> {
        use wasm_bindgen::JsCast;
        let failure = || {
            js_error(
                "ContinuationStorageError",
                "temporary authorization storage failed",
            )
        };
        let function = js_sys::Reflect::get(
            &self.temporary_storage,
            &JsValue::from_str(name),
        )
        .map_err(|_| failure())?
        .dyn_into::<Function>()
        .map_err(|_| failure())?;
        let args = js_sys::Array::new();
        for argument in arguments {
            args.push(argument);
        }
        function
            .apply(&self.temporary_storage, &args)
            .map_err(|_| failure())
    }

    fn store_continuation(&self, value: &str) -> Result<(), JsValue> {
        if value.len() > 8192 {
            return Err(authorization_error(
                AuthorizationError::InvalidCallback,
            ));
        }
        self.storage_call(
            "setItem",
            &[
                JsValue::from_str(&self.storage_key()),
                JsValue::from_str(value),
            ],
        )?;
        Ok(())
    }

    fn load_continuation(&self) -> Result<Option<String>, JsValue> {
        let value = self.storage_call(
            "getItem",
            &[JsValue::from_str(&self.storage_key())],
        )?;
        if value.is_null() {
            return Ok(None);
        }
        let value = value
            .as_string()
            .filter(|value| value.len() <= 8192)
            .ok_or_else(|| {
                authorization_error(AuthorizationError::InvalidCallback)
            })?;
        Ok(Some(value))
    }

    fn remove_continuation(&self) -> Result<(), JsValue> {
        self.storage_call(
            "removeItem",
            &[JsValue::from_str(&self.storage_key())],
        )?;
        Ok(())
    }

    fn remove_owned_continuation(&self) -> Result<(), JsValue> {
        let owned = self.continuation.borrow();
        if owned.is_some()
            && self.load_continuation()?.as_ref() == owned.as_ref()
        {
            self.remove_continuation()?;
        }
        Ok(())
    }

    fn connected_storage(&self) -> Result<OneDriveStorage, JsValue> {
        self.storage.borrow().clone().ok_or_else(|| {
            js_error("DisconnectedError", "storage is disconnected")
        })
    }
}

pub(in crate::drivers::browser) struct MountedOneDrive {
    storage: OneDriveStorage,
    saves: Rc<BrowserSaveOwner>,
    reads: Rc<BrowserReads>,
}

impl MountedOneDrive {
    pub(in crate::drivers::browser) async fn flush(
        &self,
    ) -> Result<(), JsValue> {
        self.saves.state.flush(&self.reads).await
    }
}

#[async_trait::async_trait(?Send)]
impl Storage for MountedOneDrive {
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    async fn read_dir(
        &self,
        path: StoragePath,
    ) -> Result<DirStream, ReadDirError> {
        let read = self.reads.begin(&self.saves);
        let stream = self.storage.read_dir(path).await?;
        Ok(Box::pin(stream.map(move |entry| {
            let _read = &read;
            entry
        })))
    }

    async fn read_file_at(
        &self,
        path: StoragePath,
        writer: &mut (dyn AsyncWrite + Unpin),
        range: Range<u64>,
    ) -> Result<u64, ReadFileAtError> {
        let _read = self.reads.begin(&self.saves);
        self.storage.read_file_at(path, writer, range).await
    }
}

struct HostSaveError;

struct BrowserSaveOwner {
    state: Rc<BrowserSaves>,
    // Dropped after the host, mounts, and their outstanding reads are gone.
    stop: OnceCell<oneshot::Sender<()>>,
}

#[derive(Default)]
struct BrowserReads {
    active: Cell<usize>,
    drained: RefCell<Vec<oneshot::Sender<()>>>,
}

impl BrowserReads {
    fn begin(self: &Rc<Self>, owner: &Rc<BrowserSaveOwner>) -> BrowserRead {
        self.active.set(self.active.get() + 1);
        BrowserRead {
            reads: Rc::clone(self),
            _owner: Rc::clone(owner),
        }
    }

    async fn drain(&self) {
        if self.active.get() != 0 {
            let (sender, drained) = oneshot::channel();
            self.drained.borrow_mut().push(sender);
            let _ = drained.await;
        }
    }
}

struct BrowserRead {
    reads: Rc<BrowserReads>,
    _owner: Rc<BrowserSaveOwner>,
}

impl Drop for BrowserRead {
    fn drop(&mut self) {
        let active = self.reads.active.get() - 1;
        self.reads.active.set(active);
        if active == 0 {
            self.reads.drained.borrow_mut().clear();
        }
    }
}

struct BrowserSaves {
    connector: OneDriveConnector,
    initial_generation: u64,
    committed: Cell<Option<u64>>,
    failed: Cell<Option<u64>>,
    callback: OnceCell<Function>,
    writer: futures::lock::Mutex<()>,
}

impl BrowserSaves {
    fn saved_generation(&self) -> u64 {
        self.committed.get().unwrap_or(self.initial_generation)
    }

    fn snapshot(&self) -> Option<CredentialUpdate> {
        self.connector.credential_snapshot(self.saved_generation())
    }

    async fn flush(
        self: &Rc<Self>,
        reads: &BrowserReads,
    ) -> Result<(), JsValue> {
        let callback = self
            .callback
            .get()
            .ok_or_else(|| host_save_error(HostSaveError))?;
        reads.drain().await;
        self.connector.settle_renewal().await;
        self.save_detached(callback.clone()).await
    }

    async fn save_detached(
        self: &Rc<Self>,
        callback: Function,
    ) -> Result<(), JsValue> {
        let saves = Rc::clone(self);
        let (sender, receiver) = oneshot::channel();
        wasm_bindgen_futures::spawn_local(async move {
            let _ = sender.send(saves.save(&callback).await);
        });
        receiver
            .await
            .map_err(|_| host_save_error(HostSaveError))?
            .map_err(host_save_error)
    }

    async fn watch(&self, mut stopped: oneshot::Receiver<()>) {
        const INITIAL_RETRY_MS: u32 = 100;
        const MAX_RETRY_MS: u32 = 5_000;
        let callback = self.callback.get().expect("registered writer");
        let mut retry = None;
        loop {
            let ready = async move {
                if let Some(delay) = retry {
                    TimeoutFuture::new(delay).await;
                } else {
                    self.connector
                        .wait_for_update(self.saved_generation())
                        .await;
                }
            };
            futures::pin_mut!(ready);
            if let Either::Left(_) = select(&mut stopped, ready).await {
                break;
            }
            retry = if self.save(callback).await.is_err() {
                Some(retry.map_or(INITIAL_RETRY_MS, |delay| {
                    (delay * 2).min(MAX_RETRY_MS)
                }))
            } else {
                None
            };
        }
        self.connector.settle_renewal().await;
        let _ = self.save(callback).await;
    }

    async fn save(&self, callback: &Function) -> Result<(), HostSaveError> {
        let _writer = self.writer.lock().await;
        if let Some(registered) = self.callback.get()
            && !js_sys::Object::is(callback.as_ref(), registered.as_ref())
        {
            return Err(HostSaveError);
        }
        while let Some(update) = self.snapshot() {
            if let Err(error) =
                save_update(self.connector.identity(), callback, &update).await
            {
                self.failed.set(Some(update.generation));
                return Err(error);
            }
            self.committed.set(Some(update.generation));
            self.failed.set(None);
        }
        Ok(())
    }
}

async fn save_update(
    identity: &str,
    callback: &Function,
    update: &CredentialUpdate,
) -> Result<(), HostSaveError> {
    let encoded = update_json(identity, update)?;
    let result = callback
        .call1(&JsValue::UNDEFINED, &JsValue::from_str(&encoded))
        .map_err(|_| HostSaveError)?;
    JsFuture::from(Promise::resolve(&result))
        .await
        .map_err(|_| HostSaveError)?;
    Ok(())
}

#[derive(serde::Serialize)]
struct BrowserCredentialUpdate<'a> {
    identity: &'a str,
    generation: u64,
    storage_type: &'static str,
    fields: Vec<BrowserCredentialField<'a>>,
}

#[derive(serde::Serialize)]
struct BrowserCredentialField<'a> {
    path: &'static [&'static str],
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<&'a Value>,
}

impl OneDriveBrowserApi {
    fn invalidate_redirect_begin(&self) {
        self.redirect_begin_version
            .set(self.redirect_begin_version.get().wrapping_add(1));
    }

    fn attempt_handle(&self, attempt: AuthorizationAttempt) -> String {
        format!("{}:{}", self.attempt_scope.secret(), attempt.get())
    }

    fn owned_attempt(&self, handle: &str) -> Option<AuthorizationAttempt> {
        let (scope, id) = handle.split_once(':')?;
        let attempt = self.active_attempt.get()?;
        (scope == self.attempt_scope.secret()
            && id.parse::<u64>().ok() == Some(attempt.get()))
        .then_some(attempt)
    }
}

fn update_json(
    identity: &str,
    update: &CredentialUpdate,
) -> Result<String, HostSaveError> {
    serde_json::to_string(&BrowserCredentialUpdate {
        identity,
        generation: update.generation,
        storage_type: update.storage_type,
        fields: update
            .fields
            .iter()
            .map(|field| BrowserCredentialField {
                path: field.path,
                value: field.value.as_ref(),
            })
            .collect(),
    })
    .map_err(|_| HostSaveError)
}

fn encode(value: Value) -> Result<String, JsValue> {
    serde_json::to_string(&value).map_err(|_| host_save_error(HostSaveError))
}

pub fn storage_path(path: &str) -> Result<StoragePath, JsValue> {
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

fn host_save_error(_error: HostSaveError) -> JsValue {
    js_error("HostSaveError", "configuration could not be saved")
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

pub fn read_file_error(error: ReadFileAtError) -> JsValue {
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

#[cfg(test)]
#[path = "onedrive_browser_api_tests.rs"]
mod tests;

fn validate_redirect_origin(redirect_uri: &str) -> Result<String, JsValue> {
    let invalid = || authorization_error(AuthorizationError::Setup);
    let redirect = url::Url::parse(redirect_uri).map_err(|_| invalid())?;
    let location =
        js_sys::Reflect::get(&js_sys::global(), &JsValue::from_str("location"))
            .map_err(|_| invalid())?;
    let href = js_sys::Reflect::get(&location, &JsValue::from_str("href"))
        .map_err(|_| invalid())?
        .as_string()
        .ok_or_else(invalid)?;
    let current = url::Url::parse(&href).map_err(|_| invalid())?;
    if !matches!(redirect.scheme(), "http" | "https")
        || !matches!(current.scheme(), "http" | "https")
        || redirect.origin() != current.origin()
        || redirect.query().is_some()
        || redirect.fragment().is_some()
        || !redirect.username().is_empty()
        || redirect.password().is_some()
    {
        return Err(invalid());
    }
    Ok(href)
}

fn clear_callback_url(callback: &str) -> Result<(), JsValue> {
    let global = js_sys::global();
    let location =
        js_sys::Reflect::get(&global, &JsValue::from_str("location")).map_err(
            |_| js_error("SetupError", "callback location unavailable"),
        )?;
    if location.is_null() || location.is_undefined() {
        return Err(js_error("SetupError", "callback location unavailable"));
    }
    let href = js_sys::Reflect::get(&location, &JsValue::from_str("href"))
        .map_err(|_| js_error("SetupError", "callback location unavailable"))?;
    if href.as_string().as_deref() != Some(callback) {
        return Err(authorization_error(AuthorizationError::InvalidCallback));
    }
    let mut url = url::Url::parse(callback).map_err(|_| {
        authorization_error(AuthorizationError::InvalidCallback)
    })?;
    url.set_query(None);
    url.set_fragment(None);
    let history = js_sys::Reflect::get(&global, &JsValue::from_str("history"))
        .map_err(|_| js_error("SetupError", "callback history unavailable"))?;
    use wasm_bindgen::JsCast;
    let replace =
        js_sys::Reflect::get(&history, &JsValue::from_str("replaceState"))
            .map_err(|_| {
                js_error("SetupError", "callback history unavailable")
            })?
            .dyn_into::<Function>()
            .map_err(|_| {
                js_error("SetupError", "callback history unavailable")
            })?;
    let state = js_sys::Reflect::get(&history, &JsValue::from_str("state"))
        .map_err(|_| js_error("SetupError", "callback history unavailable"))?;
    replace
        .call3(
            &history,
            &state,
            &JsValue::from_str(""),
            &JsValue::from_str(url.as_str()),
        )
        .map_err(|_| js_error("SetupError", "callback history unavailable"))?;
    Ok(())
}

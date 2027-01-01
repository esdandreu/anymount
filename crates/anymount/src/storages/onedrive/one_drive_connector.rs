mod device_authorization;
mod redirect_authorization;

use super::{
    DEFAULT_TOKEN_EXPIRY_BUFFER_SECS, FILES_READ_WRITE, GRAPH_ENDPOINT,
    GrantBinding, GrantScope, OneDriveAccess, OneDriveConfig, OneDriveStorage,
    connect_error,
    oauth_runtime::{OAuthRuntime, RuntimeFuture},
    one_drive_storage,
};
use crate::domain::{
    Authorization, AuthorizationAttempt, AuthorizationError,
    ConnectStorageError, CredentialEdit, CredentialUpdate,
    DeviceAuthorizationFlow, RedirectAuthorizationFlow, Storage,
    StorageConnector,
};
use futures::{FutureExt, channel::oneshot, future::Shared};
use oauth2::{
    AuthUrl, ClientId, DeviceAuthorizationUrl, RefreshToken, RequestTokenError,
    Scope, TokenResponse, TokenUrl,
    basic::{BasicClient, BasicErrorResponseType, BasicTokenResponse},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::HashMap,
    fmt,
    sync::{Arc, Mutex},
    time::Duration,
};

type OAuthClient = oauth2::Client<
    oauth2::basic::BasicErrorResponse,
    BasicTokenResponse,
    oauth2::basic::BasicTokenIntrospectionResponse,
    oauth2::StandardRevocableToken,
    oauth2::basic::BasicRevocationErrorResponse,
    oauth2::EndpointSet,
    oauth2::EndpointSet,
    oauth2::EndpointNotSet,
    oauth2::EndpointNotSet,
    oauth2::EndpointSet,
>;

fn client(binding: &GrantBinding) -> Result<OAuthClient, AuthorizationError> {
    Ok(BasicClient::new(ClientId::new(binding.client_id.clone()))
        .set_auth_uri(
            AuthUrl::new(format!("{}/authorize", binding.authority))
                .map_err(|_| AuthorizationError::Setup)?,
        )
        .set_token_uri(
            TokenUrl::new(binding.token_url())
                .map_err(|_| AuthorizationError::Setup)?,
        )
        .set_device_authorization_url(
            DeviceAuthorizationUrl::new(format!(
                "{}/devicecode",
                binding.authority
            ))
            .map_err(|_| AuthorizationError::Setup)?,
        ))
}

fn sign_in_scopes(scope: GrantScope) -> impl Iterator<Item = Scope> {
    let extra_scope = if scope == GrantScope::FolderSetup {
        FILES_READ_WRITE
    } else {
        "offline_access"
    };
    [scope.oauth_scope(), extra_scope]
        .into_iter()
        .map(|scope| Scope::new(scope.into()))
}

#[derive(Serialize, Deserialize)]
struct Continuation {
    identity: String,
    binding: GrantBinding,
    access: OneDriveAccess,
    generation: u64,
    redirect: String,
    state: String,
    verifier: String,
    issued_at: u64,
    expires_at: u64,
}

enum Attempt {
    Redirect(Continuation),
    Device {
        details: oauth2::StandardDeviceAuthorizationResponse,
        expires_at: u64,
        cancel: Option<oneshot::Sender<()>>,
        interval: Duration,
    },
}

#[derive(Clone)]
pub struct RequestCredential {
    pub token: Arc<str>,
    pub generation: u64,
}
impl fmt::Debug for RequestCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RequestCredential")
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}
type RefreshFlight =
    Shared<RuntimeFuture<Result<RequestCredential, AuthorizationError>>>;

struct State {
    config: OneDriveConfig,
    request_token: Option<Arc<str>>,
    refresh: Option<(u64, RefreshFlight)>,
    refresh_failure: Option<(u64, AuthorizationError)>,
    epoch: u64,
    attempt: Option<Attempt>,
    consumed: HashMap<String, u64>,
    waiters: Vec<(u64, oneshot::Sender<u64>)>,
}
struct Session {
    identity: String,
    binding: GrantBinding,
    initial_generation: u64,
    runtime: OAuthRuntime,
    state: Mutex<State>,
}

struct RenewalGuard {
    session: OneDriveConnector,
    generation: u64,
    completed: bool,
}

impl RenewalGuard {
    fn complete(mut self) {
        self.completed = true;
    }
}

impl Drop for RenewalGuard {
    fn drop(&mut self) {
        if !self.completed {
            let mut state = self.session.0.state.lock().expect("session state");
            if state.config.credential_generation == self.generation {
                state.refresh_failure =
                    Some((self.generation, AuthorizationError::Temporary));
            }
        }
    }
}

/// Clones share live credentials and renewal outcomes.
#[derive(Clone)]
pub struct OneDriveConnector(Arc<Session>);
impl fmt::Debug for OneDriveConnector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.0.state.lock().expect("session state");
        f.debug_struct("OneDriveConnector")
            .field("generation", &state.config.credential_generation)
            .finish_non_exhaustive()
    }
}
pub fn runtime(connector: &OneDriveConnector) -> &OAuthRuntime {
    &connector.0.runtime
}

impl OneDriveConnector {
    /// Creates a connector for the resolved app registration and resource.
    pub fn new(
        mut config: OneDriveConfig,
        identity: String,
        binding: GrantBinding,
        runtime: OAuthRuntime,
    ) -> Self {
        let needs_sign_in = match config.binding.take() {
            Some(saved) => {
                saved != binding
                    || !binding.scope.allows(config.scopes.iter().flatten())
            }
            None => {
                binding.scope != GrantScope::Full || config.client_id.is_none()
            }
        };
        if needs_sign_in {
            config.access_token = None;
            config.refresh_token = None;
            config.expires_at = None;
            config.scopes = None;
        }
        let request_token = config.access_token.as_deref().map(Arc::from);
        Self(Arc::new(Session {
            identity,
            binding,
            runtime,
            initial_generation: config.credential_generation,
            state: Mutex::new(State {
                config,
                request_token,
                refresh: None,
                refresh_failure: None,
                epoch: 0,
                attempt: None,
                consumed: HashMap::new(),
                waiters: Vec::new(),
            }),
        }))
    }

    pub fn for_folder_setup(
        client_id: &str,
        identity: String,
    ) -> Result<Self, AuthorizationError> {
        let binding = GrantBinding::new(
            client_id,
            GRAPH_ENDPOINT,
            GrantScope::FolderSetup,
        );
        Ok(Self::new(
            OneDriveConfig::default(),
            identity,
            binding,
            OAuthRuntime::new()?,
        ))
    }

    /// Creates a storage handle without network I/O or sign-in.
    ///
    /// # Errors
    /// Returns sign-in required when no access or refresh credentials exist.
    pub fn connect(&self) -> Result<OneDriveStorage, ConnectStorageError> {
        let state = self.0.state.lock().expect("session state");
        if state.config.access_token.is_none()
            && state.config.refresh_token.is_none()
        {
            return Err(connect_error(AuthorizationError::SignInRequired));
        }
        Ok(one_drive_storage::new(&state.config, self.clone()))
    }

    /// Retains a provider-confirmed terminal rejection for this generation.
    pub fn reject_credentials(&self, generation: u64) {
        let mut state = self.0.state.lock().expect("session state");
        if state.config.credential_generation == generation {
            state.request_token = None;
            state.refresh_failure =
                Some((generation, AuthorizationError::SignInRequired));
            let future: RuntimeFuture<_> =
                Box::pin(async { Err(AuthorizationError::SignInRequired) });
            state.refresh = Some((generation, future.shared()));
        }
    }

    pub async fn wait_for_update(&self, after_generation: u64) -> u64 {
        let after_generation = after_generation.max(self.0.initial_generation);
        let receiver = {
            let mut state = self.0.state.lock().expect("session state");
            if state.config.credential_generation > after_generation {
                return state.config.credential_generation;
            }
            let (sender, receiver) = oneshot::channel();
            state.waiters.retain(|(_, sender)| !sender.is_canceled());
            state.waiters.push((after_generation, sender));
            receiver
        };
        receiver.await.unwrap_or(after_generation)
    }

    /// Gets provider request credentials, coordinating one detached refresh.
    ///
    /// Completed rotations survive cancellation of every requesting waiter.
    /// A failed exchange remains shared; ambiguous refreshes are never replayed.
    pub async fn request_credentials(
        &self,
        rejected_generation: Option<u64>,
    ) -> Result<RequestCredential, AuthorizationError> {
        let flight = {
            let mut state = self.0.state.lock().expect("session state");
            let generation = state.config.credential_generation;
            let rejected = rejected_generation == Some(generation);
            if rejected {
                state.request_token = None;
            }
            let buffer = if state.config.refresh_token.is_some() {
                state
                    .config
                    .token_expiry_buffer_secs
                    .unwrap_or(DEFAULT_TOKEN_EXPIRY_BUFFER_SECS)
            } else {
                0
            };
            let expired = state.config.expires_at.is_some_and(|expiry| {
                expiry <= self.0.runtime.now().saturating_add(buffer)
            });
            if !rejected && !expired {
                if let Some(token) = &state.request_token {
                    return Ok(RequestCredential {
                        token: Arc::clone(token),
                        generation,
                    });
                }
            }
            if let Some((owner, error)) = state.refresh_failure {
                if owner == generation {
                    return Err(error);
                }
            }
            let existing = state
                .refresh
                .as_ref()
                .filter(|(owner, _)| *owner == generation)
                .map(|(_, flight)| flight.clone());
            if let Some(flight) = existing {
                flight
            } else {
                let refresh = state
                    .config
                    .refresh_token
                    .clone()
                    .ok_or(AuthorizationError::SignInRequired)?;
                let oauth = client(&self.0.binding)?;
                let session = self.clone();
                let (sender, receiver) = oneshot::channel();
                let future: RuntimeFuture<_> = Box::pin(async move {
                    receiver.await.unwrap_or(Err(AuthorizationError::Temporary))
                });
                let flight = future.shared();
                state.refresh = Some((generation, flight.clone()));
                let guard = RenewalGuard {
                    session: session.clone(),
                    generation,
                    completed: false,
                };
                self.0.runtime.spawn(Box::pin(async move {
                    let result = async {
                        let scope = session.0.binding.scope;
                        let response = oauth
                            .exchange_refresh_token(&RefreshToken::new(refresh))
                            .add_scope(Scope::new(scope.oauth_scope().into()))
                            .request_async(&session.0.runtime)
                            .await
                            .map_err(classify_basic)?;
                        let mut state =
                            session.0.state.lock().expect("session state");
                        if state.config.credential_generation == generation {
                            install(
                                &mut state,
                                scope,
                                response,
                                true,
                                session.0.runtime.now(),
                            )?;
                        }
                        state
                            .request_token
                            .as_ref()
                            .map(|token| RequestCredential {
                                token: Arc::clone(token),
                                generation: state.config.credential_generation,
                            })
                            .ok_or(AuthorizationError::SignInRequired)
                    }
                    .await;
                    if let Err(error) = result {
                        let mut state =
                            session.0.state.lock().expect("session state");
                        if state.config.credential_generation == generation {
                            state.refresh_failure = Some((generation, error));
                        }
                    }
                    guard.complete();
                    let _ = sender.send(result);
                }));
                flight
            }
        };
        flight.await
    }

    pub fn retry_renewal(&self) -> bool {
        let mut state = self.0.state.lock().expect("session state");
        if matches!(
            state.refresh_failure,
            Some((_, AuthorizationError::Temporary))
        ) {
            state.refresh = None;
            state.refresh_failure = None;
            true
        } else {
            false
        }
    }
    async fn settle_renewal(&self) {
        let flight = self
            .0
            .state
            .lock()
            .expect("session state")
            .refresh
            .as_ref()
            .map(|(_, flight)| flight.clone());
        if let Some(flight) = flight {
            let _ = flight.await;
        }
    }
    /// Returns the latest credentials changed since loading the connector.
    pub fn credential_snapshot(
        &self,
        after_generation: u64,
    ) -> Option<CredentialUpdate> {
        let state = self.0.state.lock().expect("session state");
        let generation = state.config.credential_generation;
        if generation <= after_generation.max(self.0.initial_generation)
            || self.0.binding.scope == GrantScope::FolderSetup
        {
            return None;
        }
        let config = &state.config;
        let binding = &self.0.binding;
        let string = |value: &String| Value::String(value.clone());
        let field = |path: &'static [&'static str], value| CredentialEdit {
            path,
            value,
        };
        Some(CredentialUpdate {
            generation,
            storage_type: "onedrive",
            fields: vec![
                field(
                    &["access_token"],
                    config.access_token.as_ref().map(string),
                ),
                field(
                    &["refresh_token"],
                    config.refresh_token.as_ref().map(string),
                ),
                field(&["expires_at"], config.expires_at.map(Value::from)),
                field(
                    &["scopes"],
                    config.scopes.as_ref().map(|scopes| {
                        Value::Array(scopes.iter().map(string).collect())
                    }),
                ),
                field(
                    &["binding", "provider"],
                    Some(string(&binding.provider)),
                ),
                field(
                    &["binding", "client_id"],
                    Some(string(&binding.client_id)),
                ),
                field(
                    &["binding", "authority"],
                    Some(string(&binding.authority)),
                ),
                field(
                    &["binding", "resource"],
                    Some(string(&binding.resource)),
                ),
                field(
                    &["binding", "scope"],
                    Some(
                        serde_json::to_value(binding.scope)
                            .expect("grant scope"),
                    ),
                ),
                field(
                    &["credential_generation"],
                    Some(Value::from(generation)),
                ),
            ],
        })
    }
}

fn cancel_attempt(state: &mut State) {
    state.epoch += 1;
    match state.attempt.take() {
        Some(Attempt::Redirect(record)) => {
            state.consumed.insert(record.state, record.expires_at);
        }
        Some(Attempt::Device {
            cancel: Some(sender),
            ..
        }) => {
            let _ = sender.send(());
        }
        _ => {}
    }
}
fn install(
    state: &mut State,
    scope: GrantScope,
    response: BasicTokenResponse,
    renewal: bool,
    now: u64,
) -> Result<(), AuthorizationError> {
    if !scope.allows(
        response
            .scopes()
            .into_iter()
            .flatten()
            .map(|scope| scope.as_str()),
    ) {
        return Err(AuthorizationError::PermissionDenied);
    }
    let generation = state
        .config
        .credential_generation
        .checked_add(1)
        .ok_or(AuthorizationError::Setup)?;
    state.config.access_token = Some(response.access_token().secret().clone());
    state.request_token =
        Some(Arc::from(response.access_token().secret().as_str()));
    let replacement = if scope == GrantScope::FolderSetup {
        None
    } else {
        response.refresh_token().map(|token| token.secret().clone())
    };
    if !renewal || replacement.is_some() {
        state.config.refresh_token = replacement;
    }
    state.config.expires_at = response
        .expires_in()
        .map(|duration| now.saturating_add(duration.as_secs()));
    if !renewal || response.scopes().is_some() {
        state.config.scopes = response.scopes().map(|scopes| {
            scopes.iter().map(|scope| scope.to_string()).collect()
        });
    }
    state.config.credential_generation = generation;
    state.refresh = None;
    state.refresh_failure = None;
    for (_, sender) in state
        .waiters
        .extract_if(.., |(after, _)| generation > *after)
    {
        let _ = sender.send(generation);
    }
    Ok(())
}
fn classify_basic(
    error: RequestTokenError<
        AuthorizationError,
        oauth2::basic::BasicErrorResponse,
    >,
) -> AuthorizationError {
    match error {
        RequestTokenError::Request(error) => error,
        RequestTokenError::ServerResponse(response) => {
            classify_code(response.error())
        }
        _ => AuthorizationError::Temporary,
    }
}
fn classify_code(code: &BasicErrorResponseType) -> AuthorizationError {
    match code {
        BasicErrorResponseType::InvalidGrant => {
            AuthorizationError::SignInRequired
        }
        BasicErrorResponseType::Extension(code) => match code.as_str() {
            "interaction_required" | "login_required" | "consent_required" => {
                AuthorizationError::SignInRequired
            }
            "access_denied" | "authorization_declined" => {
                AuthorizationError::Declined
            }
            "temporarily_unavailable" | "server_error" => {
                AuthorizationError::Temporary
            }
            _ => AuthorizationError::Setup,
        },
        _ => AuthorizationError::Setup,
    }
}

#[async_trait::async_trait(?Send)]
impl StorageConnector for OneDriveConnector {
    fn authorization(&self) -> Option<&dyn Authorization> {
        Some(self)
    }

    async fn connect(&self) -> Result<Box<dyn Storage>, ConnectStorageError> {
        Ok(Box::new(self.connect()?))
    }
}

#[async_trait::async_trait(?Send)]
impl Authorization for OneDriveConnector {
    fn device(&self) -> Option<&dyn DeviceAuthorizationFlow> {
        Some(self)
    }
    fn redirect(&self) -> Option<&dyn RedirectAuthorizationFlow> {
        Some(self)
    }
    fn cancel(&self, attempt: AuthorizationAttempt) {
        let mut state = self.0.state.lock().expect("session state");
        if state.epoch == attempt.get() {
            cancel_attempt(&mut state);
        }
    }
    fn retry_renewal(&self) -> bool {
        self.retry_renewal()
    }
    async fn settle_renewal(&self) {
        self.settle_renewal().await;
    }
    fn credential_snapshot(
        &self,
        after_generation: u64,
    ) -> Option<CredentialUpdate> {
        self.credential_snapshot(after_generation)
    }
    async fn wait_for_update(&self, after_generation: u64) -> u64 {
        self.wait_for_update(after_generation).await
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::AuthorizationError;
    use crate::domain::{Storage, StoragePath};
    use crate::storages::onedrive::test_utils::{
        FakeOAuthRuntime, config, connector, credential_field, snapshot, token,
        with_runtime,
    };
    use futures::FutureExt;
    use serde_json::json;

    #[tokio::test(flavor = "current_thread")]
    async fn update_waiter_only_resolves_for_a_newer_generation() {
        let fake = FakeOAuthRuntime::new(1000);
        let owner = connector(&fake);
        let mut waiting = Box::pin(owner.wait_for_update(1));
        assert!(waiting.as_mut().now_or_never().is_none());
        fake.push_json(200, token("first-access", None));
        owner
            .request_credentials(Some(0))
            .await
            .expect("first rotation");
        assert!(waiting.as_mut().now_or_never().is_none());
        fake.push_json(200, token("second-access", None));
        owner
            .request_credentials(Some(1))
            .await
            .expect("second rotation");
        assert_eq!(waiting.await, 2);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn opaque_unknown_expiry_access_only_credentials_need_no_refresh() {
        let fake = FakeOAuthRuntime::new(1000);
        let mut config = config();
        config.refresh_token = None;
        let owner = with_runtime(config, "record".into(), fake.runtime())
            .expect("session");
        for _ in 0..3 {
            assert_eq!(
                &*owner
                    .request_credentials(None)
                    .await
                    .expect("opaque access")
                    .token,
                "opaque-old-access"
            );
        }
        assert!(fake.requests().is_empty());
        assert_eq!(
            owner.request_credentials(Some(0)).await.err(),
            Some(AuthorizationError::SignInRequired)
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn access_only_token_remains_usable_until_actual_expiry() {
        let fake = FakeOAuthRuntime::new(1000);
        let mut config = config();
        config.refresh_token = None;
        config.token_expiry_buffer_secs = None;
        config.expires_at = Some(1030);
        let owner = with_runtime(config, "record".into(), fake.runtime())
            .expect("session");
        assert_eq!(
            &*owner
                .request_credentials(None)
                .await
                .expect("still valid")
                .token,
            "opaque-old-access"
        );
        fake.advance(30);
        assert_eq!(
            owner.request_credentials(None).await.err(),
            Some(AuthorizationError::SignInRequired)
        );
        assert!(fake.requests().is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn multiple_connections_share_one_refresh_and_preserve_omitted_refresh_token()
     {
        let fake = FakeOAuthRuntime::new(1000);
        let mut config = config();
        config.expires_at = Some(999);
        let owner = with_runtime(config, "record".into(), fake.runtime())
            .expect("session");
        let first = owner.connect().expect("first connection");
        let second = owner.connect().expect("second connection");
        fake.push_json(200, token("rotated-access", None));
        fake.push_json(200, json!({"value":[]}));
        fake.push_json(200, json!({"value":[]}));
        let (left, right) = futures::join!(
            first.read_dir(StoragePath::root()),
            second.read_dir(StoragePath::root())
        );
        assert!(left.is_ok() && right.is_ok());
        assert_eq!(
            fake.requests()
                .iter()
                .filter(|request| request.method == "POST")
                .count(),
            1
        );
        assert_eq!(snapshot(&owner)["refresh_token"], "old-refresh");
        assert_eq!(snapshot(&owner)["credential_generation"], 1);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn concurrent_refresh_failure_is_shared_and_not_replayed() {
        for (response, expected) in [
            (
                json!({"error":"temporarily_unavailable"}),
                AuthorizationError::Temporary,
            ),
            (
                json!({"error":"invalid_grant"}),
                AuthorizationError::SignInRequired,
            ),
            (json!({"error":"invalid_client"}), AuthorizationError::Setup),
        ] {
            let fake = FakeOAuthRuntime::new(1000);
            let mut config = config();
            config.expires_at = Some(999);
            let owner = with_runtime(config, "record".into(), fake.runtime())
                .expect("session");
            fake.push_json(400, response);
            let (left, right) = futures::join!(
                owner.request_credentials(None),
                owner.request_credentials(None)
            );
            assert_eq!(left.err(), Some(expected));
            assert_eq!(right.err(), Some(expected));
            assert_eq!(
                owner.request_credentials(None).await.err(),
                Some(expected)
            );
            assert_eq!(fake.requests().len(), 1);
            assert!(owner.credential_snapshot(0).is_none());
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn cancelled_waiter_does_not_lose_completed_rotation_or_other_connection()
     {
        let fake = FakeOAuthRuntime::new(1000);
        let mut config = config();
        config.expires_at = Some(999);
        let owner = with_runtime(config, "record".into(), fake.runtime())
            .expect("session");
        let response = fake.defer_response();
        let mut waiter = Box::pin(owner.request_credentials(None));
        assert!(waiter.as_mut().now_or_never().is_none());
        drop(waiter);
        tokio::task::yield_now().await;
        response
            .send(
                oauth2::http::Response::builder()
                    .status(200)
                    .header("content-type", "application/json")
                    .body(
                        serde_json::to_vec(&token(
                            "new-access",
                            Some("replacement-refresh"),
                        ))
                        .expect("response"),
                    )
                    .expect("response"),
            )
            .expect("refresh still owns response");
        let credential =
            owner.request_credentials(None).await.expect("other waiter");
        assert_eq!(&*credential.token, "new-access");
        assert_eq!(snapshot(&owner)["refresh_token"], "replacement-refresh");
        assert_eq!(fake.requests().len(), 1);
    }

    #[test]
    fn runtime_shutdown_marks_abandoned_worker_as_retryable() {
        let fake = FakeOAuthRuntime::new(1000);
        let mut config = config();
        config.expires_at = Some(999);
        let owner = with_runtime(config, "record".into(), fake.runtime())
            .expect("session");
        let _response = fake.defer_response();
        let worker_owner = owner.clone();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            runtime.block_on(async {
                let mut waiter =
                    Box::pin(worker_owner.request_credentials(None));
                assert!(waiter.as_mut().now_or_never().is_none());
                drop(waiter);
                tokio::task::yield_now().await;
            });
        })
        .join()
        .expect("runtime thread");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            assert_eq!(
                owner.request_credentials(None).await.err(),
                Some(AuthorizationError::Temporary)
            );
            assert_eq!(fake.requests().len(), 1);
            assert!(owner.retry_renewal());
            fake.push_json(200, token("new", None));
            assert!(owner.request_credentials(None).await.is_ok());
            assert_eq!(fake.requests().len(), 2);
        });
    }

    #[tokio::test(flavor = "current_thread")]
    async fn abandoned_failed_refresh_is_published_and_requires_explicit_retry()
    {
        let fake = FakeOAuthRuntime::new(1000);
        let mut config = config();
        config.expires_at = Some(999);
        let owner = with_runtime(config, "record".into(), fake.runtime())
            .expect("session");
        let response = fake.defer_response();
        let mut waiter = Box::pin(owner.request_credentials(None));
        assert!(waiter.as_mut().now_or_never().is_none());
        drop(waiter);
        tokio::task::yield_now().await;
        response
            .send(
                oauth2::http::Response::builder()
                    .status(503)
                    .header("content-type", "application/json")
                    .body(br#"{"error":"temporarily_unavailable"}"#.to_vec())
                    .expect("response"),
            )
            .expect("worker");
        tokio::task::yield_now().await;
        assert_eq!(
            owner.request_credentials(None).await.err(),
            Some(AuthorizationError::Temporary)
        );
        assert_eq!(fake.requests().len(), 1);
        assert!(owner.retry_renewal());
        fake.push_json(200, token("new", None));
        assert!(owner.request_credentials(None).await.is_ok());
        assert_eq!(fake.requests().len(), 2);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn snapshots_are_non_consuming_and_other_connectors_remain_independent()
     {
        let fake = FakeOAuthRuntime::new(1000);
        let owner = connector(&fake);
        let copy = connector(&fake);
        fake.push_json(200, token("first-access", Some("first-refresh")));
        owner
            .request_credentials(Some(0))
            .await
            .expect("first rotation");
        let first = owner.credential_snapshot(0).expect("first snapshot");
        assert_eq!(first.generation, 1);
        assert_eq!(
            owner
                .credential_snapshot(0)
                .expect("same snapshot")
                .generation,
            1
        );
        assert!(owner.credential_snapshot(1).is_none());

        fake.push_json(200, token("second-access", Some("second-refresh")));
        owner
            .request_credentials(Some(1))
            .await
            .expect("second rotation");
        let second = owner.credential_snapshot(1).expect("second snapshot");
        assert_eq!(second.generation, 2);
        assert_eq!(
            credential_field(&first, &["access_token"]),
            Some(&json!("first-access"))
        );
        assert_eq!(
            credential_field(&second, &["access_token"]),
            Some(&json!("second-access"))
        );
        assert_eq!(
            &*owner.request_credentials(None).await.expect("usable").token,
            "second-access"
        );
        assert_eq!(
            &*copy
                .request_credentials(None)
                .await
                .expect("independent copy")
                .token,
            "opaque-old-access"
        );
        assert!(copy.credential_snapshot(0).is_none());
        assert_eq!(fake.requests().len(), 2);
    }
}

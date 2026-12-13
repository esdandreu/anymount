use super::runtime::{OAuthRuntime, RuntimeFuture};
use super::{
    ANYMOUNT_AZURE_APP_CLIENT_ID, DEFAULT_TOKEN_EXPIRY_BUFFER_SECS,
    GrantBinding, OneDriveConfig, OneDriveStorage, connect_error,
};
use crate::domain::{
    Authorization, AuthorizationAttempt, AuthorizationError,
    ConnectStorageError, CredentialEdit, CredentialUpdate, DeviceAuthorization,
    DeviceAuthorizationFlow, RedirectAuthorization, RedirectAuthorizationFlow,
    Storage, StorageConnector,
};
use crate::drivers::OwnershipGuard;
use futures::{
    FutureExt,
    channel::oneshot,
    future::{Either, LocalBoxFuture, Shared, select},
};
use oauth2::{
    AuthUrl, AuthorizationCode, ClientId, CsrfToken, DeviceAuthorizationUrl,
    DeviceCodeErrorResponse, DeviceCodeErrorResponseType, PkceCodeChallenge,
    PkceCodeVerifier, RedirectUrl, RefreshToken, RequestTokenError, Scope,
    TokenResponse, TokenUrl,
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

const AUTH_URL: &str =
    "https://login.microsoftonline.com/common/oauth2/v2.0/authorize";
const TOKEN_URL: &str =
    "https://login.microsoftonline.com/common/oauth2/v2.0/token";
const DEVICE_URL: &str =
    "https://login.microsoftonline.com/common/oauth2/v2.0/devicecode";
const CONTINUATION_LIFETIME: u64 = 600;
const MAX_CONTINUATION_BYTES: usize = 8192;
// Refuse excess sign-in attempts rather than evicting a still-replayable record.
const MAX_RECENT_ATTEMPTS: usize = 32;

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

fn client(config: &OneDriveConfig) -> Result<OAuthClient, AuthorizationError> {
    Ok(
        BasicClient::new(ClientId::new(config.expected_binding().client_id))
            .set_auth_uri(
                AuthUrl::new(AUTH_URL.into())
                    .map_err(|_| AuthorizationError::Setup)?,
            )
            .set_token_uri(
                TokenUrl::new(TOKEN_URL.into())
                    .map_err(|_| AuthorizationError::Setup)?,
            )
            .set_device_authorization_url(
                DeviceAuthorizationUrl::new(DEVICE_URL.into())
                    .map_err(|_| AuthorizationError::Setup)?,
            ),
    )
}

#[derive(Serialize, Deserialize)]
struct Continuation {
    identity: String,
    binding: GrantBinding,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OneDriveStatus {
    pub stage: &'static str,
    pub generation: u64,
    pub outcome: Option<AuthorizationError>,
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
    ownership: Option<OwnershipGuard>,
}
struct Session {
    identity: String,
    initial_generation: u64,
    runtime: OAuthRuntime,
    state: Mutex<State>,
}

struct DevicePollGuard<'a> {
    session: &'a Session,
    epoch: u64,
    next_interval: Option<Duration>,
}

impl Drop for DevicePollGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.session.state.lock().expect("session state");
        if state.epoch != self.epoch {
            return;
        }
        if let Some(Attempt::Device {
            cancel, interval, ..
        }) = state.attempt.as_mut()
        {
            if let Some(next_interval) = self.next_interval {
                *interval = next_interval;
                *cancel = None;
            } else {
                // The provider may already have consumed the code.
                state.attempt = None;
            }
        }
    }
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
impl OneDriveConnector {
    /// Retains the record lock while detached credential work uses this session.
    pub fn retain_ownership(&self, guard: OwnershipGuard) {
        self.0.state.lock().expect("session state").ownership = Some(guard);
    }

    /// Creates an independent connector using the supplied runtime.
    ///
    /// # Errors
    /// Rejects unsupported resource endpoints and mismatched grant bindings.
    pub(in crate::storages::onedrive) fn with_runtime(
        config: OneDriveConfig,
        identity: String,
        runtime: OAuthRuntime,
    ) -> Result<Self, AuthorizationError> {
        config.validate()?;
        let request_token = config.access_token.as_deref().map(Arc::from);
        Ok(Self(Arc::new(Session {
            identity,
            runtime,
            initial_generation: config.credential_generation,
            state: Mutex::new(State {
                config,
                request_token,
                refresh: None,
                refresh_failure: None,
                epoch: 0,
                attempt: None,
                ownership: None,
                consumed: HashMap::new(),
                waiters: Vec::new(),
            }),
        })))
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
        Ok(OneDriveStorage::new(&state.config, self.clone()))
    }

    pub fn status(&self) -> OneDriveStatus {
        let state = self.0.state.lock().expect("session state");
        let (stage, outcome) = match &state.attempt {
            Some(Attempt::Redirect(_)) => ("redirect.awaiting_callback", None),
            Some(Attempt::Device {
                cancel: Some(_), ..
            }) => ("device.polling", None),
            Some(Attempt::Device { .. }) => ("device.awaiting_user", None),
            None => match (state.refresh_failure, &state.refresh) {
                (Some((_, error)), _) => ("refresh.failed", Some(error)),
                (None, Some(_)) => ("refresh.pending", None),
                (None, None) => ("credentials.ready", None),
            },
        };
        OneDriveStatus {
            stage,
            generation: state.config.credential_generation,
            outcome,
        }
    }
    pub(in crate::storages::onedrive) fn runtime(&self) -> &OAuthRuntime {
        &self.0.runtime
    }

    /// Returns the host-owned configuration identity, not a token identifier.
    pub fn identity(&self) -> &str {
        &self.0.identity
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
                let oauth = client(&state.config)?;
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
                        let response = oauth
                            .exchange_refresh_token(&RefreshToken::new(refresh))
                            .request_async(&session.0.runtime)
                            .await
                            .map_err(classify_basic)?;
                        let mut state =
                            session.0.state.lock().expect("session state");
                        if state.config.credential_generation == generation {
                            install(
                                &mut state,
                                response,
                                true,
                                session.0.runtime.now(),
                            );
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
    pub async fn begin_redirect(
        &self,
        redirect_uri: &str,
    ) -> Result<RedirectAuthorization, AuthorizationError> {
        let redirect = url::Url::parse(redirect_uri)
            .map_err(|_| AuthorizationError::Setup)?;
        self.begin_redirect_inner(redirect, false)
    }

    /// Begins a redirect bound to a host-verified HTTP(S) origin.
    ///
    /// # Errors
    ///
    /// Rejects invalid redirects and redirects outside the current origin.
    pub async fn begin_redirect_same_origin(
        &self,
        redirect_uri: &str,
        origin: &str,
    ) -> Result<RedirectAuthorization, AuthorizationError> {
        let redirect = url::Url::parse(redirect_uri)
            .map_err(|_| AuthorizationError::Setup)?;
        let origin =
            url::Url::parse(origin).map_err(|_| AuthorizationError::Setup)?;
        if !matches!(redirect.scheme(), "http" | "https")
            || redirect.origin() != origin.origin()
        {
            return Err(AuthorizationError::Setup);
        }
        self.begin_redirect_inner(redirect, true)
    }

    fn begin_redirect_inner(
        &self,
        redirect: url::Url,
        same_origin: bool,
    ) -> Result<RedirectAuthorization, AuthorizationError> {
        if redirect.query().is_some()
            || redirect.fragment().is_some()
            || !redirect.username().is_empty()
            || redirect.password().is_some()
        {
            return Err(AuthorizationError::Setup);
        }
        if redirect.scheme() != "https"
            && redirect.scheme() != "anymount"
            && !(redirect.scheme() == "http"
                && (same_origin
                    || matches!(
                        redirect.host_str(),
                        Some("localhost" | "127.0.0.1" | "[::1]")
                    )))
        {
            return Err(AuthorizationError::Setup);
        }
        let mut state = self.0.state.lock().expect("session state");
        cancel_attempt(&mut state);
        state
            .consumed
            .retain(|_, expiry| *expiry > self.0.runtime.now());
        if state.consumed.len() >= MAX_RECENT_ATTEMPTS {
            return Err(AuthorizationError::Setup);
        }
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let oauth = client(&state.config)?.set_redirect_uri(
            RedirectUrl::new(redirect.to_string())
                .map_err(|_| AuthorizationError::Setup)?,
        );
        let (url, correlation) = oauth
            .authorize_url(CsrfToken::new_random)
            .set_pkce_challenge(challenge)
            .add_scope(Scope::new("Files.ReadWrite".into()))
            .add_scope(Scope::new("offline_access".into()))
            .url();
        let now = self.0.runtime.now();
        let record = Continuation {
            identity: self.0.identity.clone(),
            binding: state.config.expected_binding(),
            generation: state.config.credential_generation,
            redirect: redirect.to_string(),
            state: correlation.secret().clone(),
            verifier: verifier.secret().clone(),
            issued_at: now,
            expires_at: now.saturating_add(CONTINUATION_LIFETIME),
        };
        let continuation = serde_json::to_string(&record)
            .map_err(|_| AuthorizationError::Setup)?;
        if continuation.len() > MAX_CONTINUATION_BYTES {
            return Err(AuthorizationError::Setup);
        }
        let expires_at = record.expires_at;
        state.attempt = Some(Attempt::Redirect(record));
        Ok(RedirectAuthorization {
            attempt: AuthorizationAttempt::new(state.epoch),
            authorization_url: url.into(),
            continuation,
            expires_at,
        })
    }
    /// Restores a host-retained continuation after full-page navigation.
    ///
    /// The host must retain only its newest attempt and atomically remove it
    /// before completion. Long-lived configurations never store continuations.
    pub fn resume_redirect(
        &self,
        continuation: &str,
    ) -> Result<AuthorizationAttempt, AuthorizationError> {
        if continuation.len() > MAX_CONTINUATION_BYTES {
            return Err(AuthorizationError::InvalidCallback);
        }
        let record: Continuation = serde_json::from_str(continuation)
            .map_err(|_| AuthorizationError::InvalidCallback)?;
        let mut state = self.0.state.lock().expect("session state");
        state
            .consumed
            .retain(|_, expiry| *expiry > self.0.runtime.now());
        if state.consumed.len() >= MAX_RECENT_ATTEMPTS {
            return Err(AuthorizationError::Setup);
        }
        if record.identity != self.0.identity
            || record.binding != state.config.expected_binding()
            || record.generation != state.config.credential_generation
            || record.state.is_empty()
            || record.verifier.len() < 43
            || record.verifier.len() > 128
            || record.expires_at.saturating_sub(record.issued_at)
                > CONTINUATION_LIFETIME
            || record.issued_at > self.0.runtime.now()
            || state.consumed.contains_key(&record.state)
            || state.attempt.is_some()
        {
            return Err(AuthorizationError::InvalidCallback);
        }
        if record.expires_at <= self.0.runtime.now() {
            return Err(AuthorizationError::Expired);
        }
        state.epoch += 1;
        state.attempt = Some(Attempt::Redirect(record));
        Ok(AuthorizationAttempt::new(state.epoch))
    }
    /// Checks a callback before the host consumes its persisted continuation.
    ///
    /// # Errors
    ///
    /// Rejects stale, malformed, expired, or mismatched callbacks without
    /// changing the active attempt or its persisted host record.
    pub fn validate_redirect_callback(
        &self,
        callback: &str,
    ) -> Result<(), AuthorizationError> {
        let state = self.0.state.lock().expect("session state");
        let Some(Attempt::Redirect(record)) = &state.attempt else {
            return Err(AuthorizationError::InvalidCallback);
        };
        callback_outcome(record, callback, self.0.runtime.now()).map(|_| ())
    }

    fn claim_redirect(
        &self,
        callback: &str,
    ) -> Result<
        LocalBoxFuture<'_, Result<(), AuthorizationError>>,
        AuthorizationError,
    > {
        let (record, epoch, generation, outcome) = {
            let mut state = self.0.state.lock().expect("session state");
            let Some(Attempt::Redirect(record)) = &state.attempt else {
                return Err(AuthorizationError::InvalidCallback);
            };
            let outcome =
                callback_outcome(record, callback, self.0.runtime.now())?;
            let Some(Attempt::Redirect(record)) = state.attempt.take() else {
                unreachable!("validated redirect under the session lock");
            };
            state
                .consumed
                .insert(record.state.clone(), record.expires_at);
            (
                record,
                state.epoch,
                state.config.credential_generation,
                outcome,
            )
        };
        Ok(async move {
            let (oauth, code) = {
                let state = self.0.state.lock().expect("session state");
                if state.epoch != epoch {
                    return Err(AuthorizationError::Cancelled);
                }
                let code = outcome?;
                if state.config.credential_generation != generation {
                    return Err(AuthorizationError::Cancelled);
                }
                let oauth = client(&state.config)?.set_redirect_uri(
                    RedirectUrl::new(record.redirect)
                        .map_err(|_| AuthorizationError::Setup)?,
                );
                (oauth, code)
            };
            let response = oauth
                .exchange_code(AuthorizationCode::new(code))
                .set_pkce_verifier(PkceCodeVerifier::new(record.verifier))
                .request_async(&self.0.runtime)
                .await
                .map_err(classify_basic);
            let mut state = self.0.state.lock().expect("session state");
            if state.epoch != epoch {
                return Err(AuthorizationError::Cancelled);
            }
            // Renewal of the old grant during the exchange does not supersede sign-in.
            install(&mut state, response?, false, self.0.runtime.now());
            Ok(())
        }
        .boxed_local())
    }
    /// Obtains provider device instructions without synthesizing complete URLs.
    pub async fn begin_device(
        &self,
    ) -> Result<DeviceAuthorization, AuthorizationError> {
        let (oauth, epoch) = {
            let mut state = self.0.state.lock().expect("session state");
            cancel_attempt(&mut state);
            (client(&state.config)?, state.epoch)
        };
        let details = oauth
            .exchange_device_code()
            .add_scope(Scope::new("Files.ReadWrite".into()))
            .add_scope(Scope::new("offline_access".into()))
            .request_async(&self.0.runtime)
            .await;
        let mut state = self.0.state.lock().expect("session state");
        if state.epoch != epoch {
            return Err(AuthorizationError::Cancelled);
        }
        let details: oauth2::StandardDeviceAuthorizationResponse =
            details.map_err(classify_basic)?;
        let expires_at = self
            .0
            .runtime
            .now()
            .saturating_add(details.expires_in().as_secs());
        let instructions = DeviceAuthorization {
            attempt: AuthorizationAttempt::new(epoch),
            verification_uri: details.verification_uri().to_string(),
            user_code: details.user_code().secret().clone(),
            verification_uri_complete: details
                .verification_uri_complete()
                .map(|url| url.secret().clone()),
            expires_at,
        };
        state.attempt = Some(Attempt::Device {
            interval: details.interval(),
            details,
            expires_at,
            cancel: None,
        });
        Ok(instructions)
    }

    async fn poll_device(
        &self,
        attempt: AuthorizationAttempt,
    ) -> Result<(), AuthorizationError> {
        self.poll_device_guarded(attempt, || Ok(()), || Ok(()))
            .await
    }

    /// Checks host ownership before each exchange and before saving the grant.
    ///
    /// # Errors
    ///
    /// Returns an error when the authorization stops or the host rejects ownership.
    pub async fn poll_device_guarded(
        &self,
        attempt: AuthorizationAttempt,
        check: impl Fn() -> Result<(), AuthorizationError>,
        before_install: impl FnOnce() -> Result<(), AuthorizationError>,
    ) -> Result<(), AuthorizationError> {
        let epoch = attempt.get();
        let (device_code, expires_at, receiver, interval, client_id) = {
            let mut state = self.0.state.lock().expect("session state");
            if state.epoch != epoch {
                return Err(AuthorizationError::Cancelled);
            }
            let Some(Attempt::Device {
                details,
                expires_at,
                cancel,
                interval,
            }) = state.attempt.as_mut()
            else {
                return Err(AuthorizationError::InvalidCallback);
            };
            if cancel.is_some() {
                return Err(AuthorizationError::InvalidCallback);
            }
            if *expires_at <= self.0.runtime.now() {
                return Err(AuthorizationError::Expired);
            }
            let (sender, receiver) = oneshot::channel();
            *cancel = Some(sender);
            (
                details.device_code().clone(),
                *expires_at,
                receiver,
                *interval,
                state.config.client_id.clone(),
            )
        };
        let mut guard = DevicePollGuard {
            session: &self.0,
            epoch,
            next_interval: Some(interval),
        };
        let client_id =
            client_id.as_deref().unwrap_or(ANYMOUNT_AZURE_APP_CLIENT_ID);
        let poll = std::pin::pin!(async {
            let mut interval = interval;
            loop {
                // RFC 8628 requires waiting the provider interval before polling.
                guard.next_interval = Some(interval);
                self.0.runtime.sleep(interval).await;
                if self.0.runtime.now() >= expires_at {
                    return Err(AuthorizationError::Expired);
                }
                check()?;
                guard.next_interval = None;
                let result = self
                    .exchange_device_token(device_code.secret(), client_id)
                    .await?;
                match result {
                    Ok(grant) => return Ok(grant),
                    Err(error) => match error.error() {
                        DeviceCodeErrorResponseType::AuthorizationPending => {}
                        DeviceCodeErrorResponseType::SlowDown => {
                            interval =
                                interval.saturating_add(Duration::from_secs(5));
                        }
                        DeviceCodeErrorResponseType::AccessDenied => {
                            return Err(AuthorizationError::Declined);
                        }
                        DeviceCodeErrorResponseType::ExpiredToken => {
                            return Err(AuthorizationError::Expired);
                        }
                        DeviceCodeErrorResponseType::Basic(code) => {
                            return Err(classify_code(code));
                        }
                    },
                }
            }
        });
        let result = match select(receiver, poll).await {
            Either::Left(_) => return Err(AuthorizationError::Cancelled),
            Either::Right((result, _)) => result,
        };
        {
            let mut state = self.0.state.lock().expect("session state");
            if state.epoch != epoch {
                return Err(AuthorizationError::Cancelled);
            }
            state.attempt = None;
        }
        before_install()?;
        let mut state = self.0.state.lock().expect("session state");
        if state.epoch != epoch {
            return Err(AuthorizationError::Cancelled);
        }
        install(&mut state, result?, false, self.0.runtime.now());
        Ok(())
    }

    async fn exchange_device_token(
        &self,
        device_code: &str,
        client_id: &str,
    ) -> Result<
        Result<BasicTokenResponse, DeviceCodeErrorResponse>,
        AuthorizationError,
    > {
        let body = url::form_urlencoded::Serializer::new(String::new())
            .append_pair(
                "grant_type",
                "urn:ietf:params:oauth:grant-type:device_code",
            )
            .append_pair("device_code", device_code)
            .append_pair("client_id", client_id)
            .finish();
        let request = oauth2::http::Request::builder()
            .uri(TOKEN_URL)
            .method("POST")
            .header("Accept", "application/json")
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(body.into_bytes())
            .map_err(|_| AuthorizationError::Setup)?;
        let response = self.0.runtime.request(request).await?;
        if response.status() != 200 {
            return serde_json::from_slice(response.body())
                .map(Err)
                .map_err(|_| AuthorizationError::Temporary);
        }
        let json = b"application/json";
        if let Some(value) = response.headers().get("content-type")
            && !value
                .as_bytes()
                .get(..json.len())
                .is_some_and(|media_type| media_type.eq_ignore_ascii_case(json))
        {
            return Err(AuthorizationError::Temporary);
        }
        serde_json::from_slice(response.body())
            .map(Ok)
            .map_err(|_| AuthorizationError::Temporary)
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
    /// Waits for any active credential renewal to finish.
    pub async fn settle_renewal(&self) {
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
        if generation <= after_generation.max(self.0.initial_generation) {
            return None;
        }
        let config = &state.config;
        let binding = config.binding.as_ref();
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
                    binding.map(|value| string(&value.provider)),
                ),
                field(
                    &["binding", "client_id"],
                    binding.map(|value| string(&value.client_id)),
                ),
                field(
                    &["binding", "authority"],
                    binding.map(|value| string(&value.authority)),
                ),
                field(
                    &["binding", "resource"],
                    binding.map(|value| string(&value.resource)),
                ),
                field(
                    &["credential_generation"],
                    Some(Value::from(generation)),
                ),
            ],
        })
    }
}

fn callback_outcome(
    record: &Continuation,
    callback: &str,
    now: u64,
) -> Result<Result<String, AuthorizationError>, AuthorizationError> {
    if record.expires_at <= now {
        return Err(AuthorizationError::Expired);
    }
    if callback.len() > 8192 {
        return Err(AuthorizationError::InvalidCallback);
    }
    let callback = url::Url::parse(callback)
        .map_err(|_| AuthorizationError::InvalidCallback)?;
    let mut base = callback.clone();
    base.set_query(None);
    base.set_fragment(None);
    if base.as_str() != record.redirect || callback.fragment().is_some() {
        return Err(AuthorizationError::InvalidCallback);
    }
    let (mut state, mut code, mut error) = (None, None, None);
    for (name, value) in callback.query_pairs() {
        let slot = match name.as_ref() {
            "state" => &mut state,
            "code" => &mut code,
            "error" => &mut error,
            _ => continue,
        };
        if slot.replace(value.into_owned()).is_some() {
            return Err(AuthorizationError::InvalidCallback);
        }
    }
    if state.as_deref() != Some(record.state.as_str()) {
        return Err(AuthorizationError::InvalidCallback);
    }
    match (code, error.as_deref()) {
        (Some(code), None) if !code.is_empty() => Ok(Ok(code)),
        (None, Some(error)) if !error.is_empty() => Ok(Err(match error {
            "access_denied" => AuthorizationError::Declined,
            "temporarily_unavailable" | "server_error" => {
                AuthorizationError::Temporary
            }
            _ => AuthorizationError::Setup,
        })),
        _ => Err(AuthorizationError::InvalidCallback),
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
    response: BasicTokenResponse,
    renewal: bool,
    now: u64,
) {
    state.config.access_token = Some(response.access_token().secret().clone());
    state.request_token =
        Some(Arc::from(response.access_token().secret().as_str()));
    let replacement =
        response.refresh_token().map(|token| token.secret().clone());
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
    state.config.binding = Some(state.config.expected_binding());
    state.config.credential_generation += 1;
    state.refresh = None;
    state.refresh_failure = None;
    let generation = state.config.credential_generation;
    for (_, sender) in state
        .waiters
        .extract_if(.., |(after, _)| generation > *after)
    {
        let _ = sender.send(generation);
    }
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
impl RedirectAuthorizationFlow for OneDriveConnector {
    async fn begin_redirect(
        &self,
        redirect: &str,
    ) -> Result<RedirectAuthorization, AuthorizationError> {
        self.begin_redirect(redirect).await
    }
    fn resume_redirect(
        &self,
        record: &str,
    ) -> Result<AuthorizationAttempt, AuthorizationError> {
        self.resume_redirect(record)
    }
    fn claim_redirect(
        &self,
        callback: &str,
    ) -> Result<
        LocalBoxFuture<'_, Result<(), AuthorizationError>>,
        AuthorizationError,
    > {
        self.claim_redirect(callback)
    }
}

#[async_trait::async_trait(?Send)]
impl DeviceAuthorizationFlow for OneDriveConnector {
    async fn begin_device(
        &self,
    ) -> Result<DeviceAuthorization, AuthorizationError> {
        self.begin_device().await
    }
    async fn poll_device(
        &self,
        attempt: AuthorizationAttempt,
    ) -> Result<(), AuthorizationError> {
        self.poll_device(attempt).await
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

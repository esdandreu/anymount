use super::{
    Attempt, Continuation, OneDriveConnector, cancel_attempt, classify_basic,
    files_scope, install,
};
use crate::domain::{
    AccessMode, AuthorizationAttempt, AuthorizationError,
    RedirectAuthorization, RedirectAuthorizationFlow,
};
use futures::{FutureExt, future::LocalBoxFuture};
use oauth2::{
    AuthorizationCode, CsrfToken, PkceCodeChallenge, PkceCodeVerifier,
    RedirectUrl, Scope,
};

const CONTINUATION_LIFETIME: u64 = 600;
const MAX_CONTINUATION_BYTES: usize = 8192;
// Refuse excess sign-in attempts rather than evicting a still-replayable record.
const MAX_RECENT_ATTEMPTS: usize = 32;

impl OneDriveConnector {
    pub async fn begin_redirect(
        &self,
        redirect_uri: &str,
        mode: AccessMode,
    ) -> Result<RedirectAuthorization, AuthorizationError> {
        let redirect = url::Url::parse(redirect_uri)
            .map_err(|_| AuthorizationError::Setup)?;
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
                && matches!(
                    redirect.host_str(),
                    Some("localhost" | "127.0.0.1" | "[::1]")
                ))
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
        let oauth = self.oauth_client()?.set_redirect_uri(
            RedirectUrl::new(redirect.to_string())
                .map_err(|_| AuthorizationError::Setup)?,
        );
        let (url, correlation) = oauth
            .authorize_url(CsrfToken::new_random)
            .set_pkce_challenge(challenge)
            .add_scope(files_scope(mode))
            .add_scope(Scope::new("offline_access".into()))
            .url();
        let now = self.0.runtime.now();
        let record = Continuation {
            identity: self.0.identity.clone(),
            read_only: mode == AccessMode::Read,
            binding: self.0.binding.clone(),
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
        mode: AccessMode,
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
            || record.read_only != (mode == AccessMode::Read)
            || record.binding != self.0.binding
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
                let oauth = self.oauth_client()?.set_redirect_uri(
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

#[async_trait::async_trait(?Send)]
impl RedirectAuthorizationFlow for OneDriveConnector {
    async fn begin_redirect(
        &self,
        redirect_uri: &str,
        mode: AccessMode,
    ) -> Result<RedirectAuthorization, AuthorizationError> {
        self.begin_redirect(redirect_uri, mode).await
    }
    fn resume_redirect(
        &self,
        continuation: &str,
        mode: AccessMode,
    ) -> Result<AuthorizationAttempt, AuthorizationError> {
        self.resume_redirect(continuation, mode)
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

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::{AuthorizationError, OneDriveConnector};
    use crate::domain::{
        AccessMode::{Read, ReadWrite},
        Authorization, RedirectAuthorization,
    };
    use crate::storages::onedrive::test_utils::{
        FakeOAuthRuntime, config, connector, credential_field, snapshot, token,
        with_runtime,
    };
    use futures::FutureExt;
    use serde_json::json;

    fn callback(begin: &RedirectAuthorization) -> String {
        let url = url::Url::parse(&begin.authorization_url)
            .expect("authorization URL");
        let state = url
            .query_pairs()
            .find(|(name, _)| name == "state")
            .expect("state")
            .1
            .into_owned();
        format!(
            "https://app.example/callback?code=secret-authorization-code&state={state}"
        )
    }

    #[tokio::test(flavor = "current_thread")]
    async fn redirect_survives_navigation_and_replaces_the_whole_grant_once() {
        let fake = FakeOAuthRuntime::new(1000);
        let mut config = config();
        config.binding =
            Some(config.resolve_binding(None).expect("old binding"));
        config.client_id = None;
        config.credential_generation = 5;
        let create = || {
            OneDriveConnector::new(
                config.clone(),
                "record-one".into(),
                config
                    .resolve_binding(Some("host-client"))
                    .expect("new binding"),
                fake.runtime(),
            )
        };
        let first = create();
        assert!(matches!(
            first.request_credentials(None).await,
            Err(AuthorizationError::SignInRequired)
        ));
        let begin = first
            .redirect()
            .expect("redirect capability")
            .begin_redirect("https://app.example/callback", ReadWrite)
            .await
            .expect("begin");
        let url = url::Url::parse(&begin.authorization_url).expect("URL");
        assert!(
            url.query_pairs()
                .any(|(key, value)| key == "code_challenge_method"
                    && value == "S256")
        );
        let verifier =
            serde_json::from_str::<serde_json::Value>(&begin.continuation)
                .expect("continuation")["verifier"]
                .as_str()
                .expect("verifier")
                .to_owned();
        assert!(!begin.authorization_url.contains(&verifier));
        assert!(!format!("{begin:?}").contains(&verifier));
        let resumed = create();
        let flow = resumed.redirect().expect("redirect capability");
        flow.resume_redirect(&begin.continuation, ReadWrite)
            .expect("resume after page navigation");
        let callback = callback(&begin);
        assert_eq!(
            flow.claim_redirect(
                "https://app.example/callback?code=secret&state=wrong"
            )
            .err(),
            Some(AuthorizationError::InvalidCallback)
        );
        let completion =
            flow.claim_redirect(&callback).expect("claim callback");
        assert_eq!(
            flow.claim_redirect(&callback).err(),
            Some(AuthorizationError::InvalidCallback)
        );
        assert!(fake.requests().is_empty());
        fake.push_json(200, token("new-opaque-access", None));
        completion.await.expect("complete");
        let update = snapshot(&resumed);
        assert_eq!(update["access_token"], "new-opaque-access");
        assert!(update["refresh_token"].is_null());
        let fields = resumed.credential_snapshot(0).expect("pending update");
        assert_eq!(credential_field(&fields, &["refresh_token"]), None);
        assert!(fields.fields.iter().all(|field| !matches!(
            field.path,
            ["root" | "endpoint" | "client_id" | "token_expiry_buffer_secs"]
        )));
        assert_eq!(update["expires_at"], 4600);
        assert_eq!(update["scopes"], json!(["Files.ReadWrite"]));
        assert_eq!(update["binding"]["client_id"], "host-client");
        assert_eq!(fields.generation, 6);
        assert_eq!(
            flow.resume_redirect(&begin.continuation, ReadWrite),
            Err(AuthorizationError::InvalidCallback)
        );
        assert_eq!(fake.requests().len(), 1);
        let form =
            String::from_utf8(fake.requests()[0].body.clone()).expect("form");
        assert!(form.contains("client_id=host-client"));
        assert!(form.contains("code_verifier="));
        assert!(!form.contains("client_secret"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn redirect_resume_rejects_a_different_access_mode() {
        let fake = FakeOAuthRuntime::new(1000);
        let owner = connector(&fake);
        let flow = owner.redirect().expect("redirect capability");

        for (mode, other_mode) in [(Read, ReadWrite), (ReadWrite, Read)] {
            let begin = flow
                .begin_redirect("https://app.example/callback", mode)
                .await
                .expect("begin");
            let resumed = connector(&fake);
            let resumed = resumed.redirect().expect("redirect capability");
            assert_eq!(
                resumed.resume_redirect(&begin.continuation, other_mode),
                Err(AuthorizationError::InvalidCallback)
            );
            resumed
                .resume_redirect(&begin.continuation, mode)
                .expect("resume with the original access mode");
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn redirect_completion_replaces_grant_after_concurrent_renewal() {
        let fake = FakeOAuthRuntime::new(1000);
        let owner = connector(&fake);
        let flow = owner.redirect().expect("redirect capability");
        let begin = flow
            .begin_redirect("https://app.example/callback", ReadWrite)
            .await
            .expect("begin");
        let callback = callback(&begin);
        let response = fake.defer_response();
        let mut completion =
            flow.claim_redirect(&callback).expect("claim callback");
        assert!(completion.as_mut().now_or_never().is_none());
        fake.push_json(
            200,
            token("renewed-old-grant", Some("rotated-old-grant")),
        );
        owner
            .request_credentials(Some(0))
            .await
            .expect("renew old grant");
        response
            .send(
                oauth2::http::Response::builder()
                    .status(200)
                    .header("content-type", "application/json")
                    .body(
                        serde_json::to_vec(&token("fresh-grant", None))
                            .expect("response"),
                    )
                    .expect("response"),
            )
            .expect("exchange waiting");
        completion.await.expect("complete sign-in");
        let update = snapshot(&owner);
        assert_eq!(update["access_token"], "fresh-grant");
        assert!(update["refresh_token"].is_null());
        assert_eq!(update["credential_generation"], 2);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn callbacks_reject_mismatch_expiry_cancel_supersession_and_wrong_identity()
     {
        let fake = FakeOAuthRuntime::new(1000);
        let owner = connector(&fake);
        let flow = owner.redirect().expect("redirect capability");
        let begin = flow
            .begin_redirect("https://app.example/callback", ReadWrite)
            .await
            .expect("begin");
        let copy =
            with_runtime(config(), "other-record".into(), fake.runtime())
                .expect("copy");
        assert_eq!(
            copy.redirect()
                .expect("redirect capability")
                .resume_redirect(&begin.continuation, ReadWrite),
            Err(AuthorizationError::InvalidCallback)
        );
        owner.cancel(begin.attempt);
        assert_eq!(
            flow.claim_redirect(&callback(&begin)).err(),
            Some(AuthorizationError::InvalidCallback)
        );
        assert_eq!(
            flow.resume_redirect(&begin.continuation, ReadWrite),
            Err(AuthorizationError::InvalidCallback)
        );
        let old = flow
            .begin_redirect("https://app.example/callback", ReadWrite)
            .await
            .expect("begin");
        let latest = flow
            .begin_redirect("https://app.example/callback", ReadWrite)
            .await
            .expect("supersede");
        assert_eq!(
            flow.claim_redirect(&callback(&old)).err(),
            Some(AuthorizationError::InvalidCallback)
        );
        fake.advance(601);
        assert_eq!(
            flow.claim_redirect(&callback(&latest)).err(),
            Some(AuthorizationError::Expired)
        );
        let new_page = connector(&fake);
        assert_eq!(
            new_page
                .redirect()
                .expect("redirect capability")
                .resume_redirect(&latest.continuation, ReadWrite),
            Err(AuthorizationError::Expired)
        );
        assert!(fake.requests().is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn redirect_denial_consumes_the_callback_and_returns_no_exchange() {
        let fake = FakeOAuthRuntime::new(1000);
        let owner = connector(&fake);
        let flow = owner.redirect().expect("redirect capability");
        let begin = flow
            .begin_redirect("https://app.example/callback", ReadWrite)
            .await
            .expect("begin");
        let denial = callback(&begin)
            .replace("code=secret-authorization-code", "error=access_denied");
        let outcome = flow.claim_redirect(&denial).expect("claim denial");
        assert_eq!(
            flow.claim_redirect(&callback(&begin)).err(),
            Some(AuthorizationError::InvalidCallback)
        );
        assert_eq!(outcome.await, Err(AuthorizationError::Declined));
        assert!(fake.requests().is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn cancelled_claim_cannot_install_credentials_before_or_during_exchange()
     {
        for already_polled in [false, true] {
            let fake = FakeOAuthRuntime::new(1000);
            let owner = connector(&fake);
            let flow = owner.redirect().expect("redirect capability");
            let begin = flow
                .begin_redirect("https://app.example/callback", ReadWrite)
                .await
                .expect("begin");
            let mut completion =
                flow.claim_redirect(&callback(&begin)).expect("claim");
            let response = fake.defer_response();
            if already_polled {
                assert!(completion.as_mut().now_or_never().is_none());
                response
                    .send(
                        oauth2::http::Response::builder()
                            .status(200)
                            .header("content-type", "application/json")
                            .body(
                                serde_json::to_vec(&token(
                                    "cancelled-access",
                                    None,
                                ))
                                .expect("body"),
                            )
                            .expect("response"),
                    )
                    .expect("exchange waiting");
            }
            owner.cancel(begin.attempt);
            assert_eq!(completion.await, Err(AuthorizationError::Cancelled));
            assert_eq!(fake.requests().len(), usize::from(already_polled));
            assert!(owner.credential_snapshot(0).is_none());
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn redirect_claim_does_not_exchange_after_its_credential_generation_changes()
     {
        let fake = FakeOAuthRuntime::new(1000);
        let owner = connector(&fake);
        let flow = owner.redirect().expect("redirect capability");
        let begin = flow
            .begin_redirect("https://app.example/callback", ReadWrite)
            .await
            .expect("begin");
        let completion = flow.claim_redirect(&callback(&begin)).expect("claim");
        fake.push_json(
            200,
            token("renewed-old-grant", Some("rotated-old-grant")),
        );
        owner
            .request_credentials(Some(0))
            .await
            .expect("renew before polling claim");
        assert_eq!(completion.await, Err(AuthorizationError::Cancelled));
        assert_eq!(snapshot(&owner)["access_token"], "renewed-old-grant");
        assert_eq!(fake.requests().len(), 1);
    }
}

use super::{
    Attempt, Continuation, OneDriveConnector, cancel_attempt, classify_basic,
    client, install, sign_in_scopes,
};
use crate::domain::{
    AuthorizationAttempt, AuthorizationError, RedirectAuthorization,
    RedirectAuthorizationFlow,
};
use futures::{FutureExt, future::LocalBoxFuture};
use oauth2::{
    AuthorizationCode, CsrfToken, PkceCodeChallenge, PkceCodeVerifier,
    RedirectUrl,
};

const CONTINUATION_LIFETIME: u64 = 600;
const MAX_CONTINUATION_BYTES: usize = 8192;
// Refuse excess sign-in attempts rather than evicting a still-replayable record.
const MAX_RECENT_ATTEMPTS: usize = 32;

impl OneDriveConnector {
    pub async fn begin_redirect(
        &self,
        redirect_uri: &str,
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
        let oauth = client(&self.0.binding)?.set_redirect_uri(
            RedirectUrl::new(redirect.to_string())
                .map_err(|_| AuthorizationError::Setup)?,
        );
        let (url, correlation) = oauth
            .authorize_url(CsrfToken::new_random)
            .set_pkce_challenge(challenge)
            .add_scopes(sign_in_scopes(self.0.binding.scope))
            .url();
        let now = self.0.runtime.now();
        let record = Continuation {
            identity: self.0.identity.clone(),
            binding: self.0.binding.clone(),
            access: state.config.access.clone(),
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
    ///
    /// # Errors
    ///
    /// Rejects continuations that are invalid, expired, consumed, or no
    /// longer match the session.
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
            || record.binding != self.0.binding
            || record.access != state.config.access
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
                let oauth = client(&self.0.binding)?.set_redirect_uri(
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
            install(
                &mut state,
                self.0.binding.scope,
                response?,
                false,
                self.0.runtime.now(),
            )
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

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::{AuthorizationError, OneDriveConnector};
    use crate::domain::{
        Authorization, ConnectStorageError, RedirectAuthorization,
    };
    use crate::storages::onedrive::{
        GRAPH_ENDPOINT, GrantBinding, GrantScope, OneDriveAccess,
        OneDriveConfig,
        test_utils::{
            FakeOAuthRuntime, config, connector, credential_field, snapshot,
            token, with_runtime,
        },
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

    #[tokio::test]
    async fn changed_grant_binding_requires_sign_in_with_current_settings() {
        let config = config();
        let binding = config.resolve_binding(None).expect("binding");
        for stale in [
            GrantBinding {
                client_id: "previous-client".into(),
                ..binding.clone()
            },
            GrantBinding {
                authority: "https://login.microsoftonline.com/organizations/oauth2/v2.0"
                    .into(),
                ..binding.clone()
            },
            GrantBinding {
                resource: "https://graph.microsoft.com/beta".into(),
                ..binding.clone()
            },
        ] {
            let fake = FakeOAuthRuntime::new(1_000);
            let mut config = config.clone();
            config.binding = Some(stale);
            config.expires_at = Some(2_000);
            config.scopes = Some(vec!["Files.ReadWrite".into()]);
            let owner = with_runtime(config, "mount".into(), fake.runtime())
                .expect("connector with current settings");
            assert!(matches!(
                owner.connect(),
                Err(ConnectStorageError::NotAuthenticated { .. })
            ));
            assert_eq!(
                owner.request_credentials(None).await.err(),
                Some(AuthorizationError::SignInRequired)
            );
            assert!(fake.requests().is_empty());

            let begin = owner
                .begin_redirect("https://app.example/callback")
                .await
                .expect("sign in");
            let url = url::Url::parse(&begin.authorization_url).expect("URL");
            assert!(url.query_pairs().any(|(name, value)| {
                name == "client_id" && value == binding.client_id
            }));
            fake.push_json(200, token("new-access", None));
            owner
                .claim_redirect(&callback(&begin))
                .expect("claim")
                .await
                .expect("complete sign-in");
            owner.connect().expect("authenticated mount");
            let update = snapshot(&owner);
            assert_eq!(update["access_token"], "new-access");
            assert!(update["refresh_token"].is_null());
            assert_eq!(update["binding"], json!(binding));
            let requests = fake.requests();
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0].url, binding.token_url());
        }
    }

    #[tokio::test]
    async fn scoped_redirect_and_renewal_never_install_a_broad_token() {
        for (access, expected_scope, tenant) in [
            (
                OneDriveAccess::AppFolder,
                "Files.ReadWrite.AppFolder",
                "common",
            ),
            (
                OneDriveAccess::Selected {
                    drive_id: "drive".into(),
                    item_id: "folder".into(),
                },
                "Files.SelectedOperations.Selected",
                "organizations",
            ),
        ] {
            let fake = FakeOAuthRuntime::new(1_000);
            let mut config = config();
            config.access = access;
            config.scopes = Some(vec!["Files.ReadWrite".into()]);
            config.binding =
                Some(config.resolve_binding(None).expect("binding"));
            let owner = with_runtime(config, "scoped".into(), fake.runtime())
                .expect("connector");
            assert!(owner.connect().is_err());

            let redirect = "https://app.example/callback";
            let rejected = owner.begin_redirect(redirect).await.expect("begin");
            let url =
                url::Url::parse(&rejected.authorization_url).expect("URL");
            assert_eq!(url.path(), format!("/{tenant}/oauth2/v2.0/authorize"));
            assert!(url.query_pairs().any(|(key, value)| key == "scope"
                && value == format!("{expected_scope} offline_access")));
            fake.push_json(200, token("broad", Some("broad-refresh")));
            assert_eq!(
                owner
                    .claim_redirect(&callback(&rejected))
                    .expect("claim")
                    .await,
                Err(AuthorizationError::PermissionDenied)
            );
            assert!(owner.connect().is_err());
            assert!(owner.credential_snapshot(0).is_none());

            let accepted = owner.begin_redirect(redirect).await.expect("retry");
            let mut grant = token("restricted", Some("restricted-refresh"));
            grant["scope"] = json!(expected_scope);
            fake.push_json(200, grant);
            owner
                .claim_redirect(&callback(&accepted))
                .expect("claim")
                .await
                .expect("sign in");
            assert_eq!(
                &*owner.request_credentials(None).await.expect("access").token,
                "restricted"
            );

            fake.push_json(200, token("broad-renewal", Some("broad-refresh")));
            assert_eq!(
                owner.request_credentials(Some(1)).await.err(),
                Some(AuthorizationError::PermissionDenied)
            );
            let requests = fake.requests();
            assert!(requests.iter().all(|request|
                request.url == format!("https://login.microsoftonline.com/{tenant}/oauth2/v2.0/token")
            ));
            assert!(url::form_urlencoded::parse(&requests[2].body).any(
                |(name, value)| name == "scope" && value == expected_scope
            ));
            let saved = snapshot(&owner);
            assert_eq!(saved["access_token"], "restricted");
            assert_eq!(saved["refresh_token"], "restricted-refresh");
            assert_eq!(saved["credential_generation"], 1);
        }
    }

    #[tokio::test]
    async fn folder_setup_sign_in_never_exports_or_renews_credentials() {
        let fake = FakeOAuthRuntime::new(1_000);
        let owner = OneDriveConnector::new(
            OneDriveConfig::default(),
            "setup".into(),
            GrantBinding::new(
                "setup-app",
                GRAPH_ENDPOINT,
                GrantScope::FolderSetup,
            ),
            fake.runtime(),
        );
        let begin = owner
            .begin_redirect("https://app.example/callback")
            .await
            .expect("setup sign-in");
        let url = url::Url::parse(&begin.authorization_url).expect("URL");
        assert_eq!(url.path(), "/organizations/oauth2/v2.0/authorize");
        assert!(url.query_pairs().any(|(key, value)| key == "scope"
            && value == "Sites.FullControl.All Files.ReadWrite"));

        let mut grant = token("setup-token", Some("unexpected-refresh"));
        grant["scope"] = json!("Sites.FullControl.All Files.ReadWrite");
        fake.push_json(200, grant);
        owner
            .claim_redirect(&callback(&begin))
            .expect("claim")
            .await
            .expect("sign in");
        assert_eq!(
            &*owner.request_credentials(None).await.expect("access").token,
            "setup-token"
        );
        assert!(owner.credential_snapshot(0).is_none());
        fake.advance(3_600);
        assert_eq!(
            owner.request_credentials(None).await.err(),
            Some(AuthorizationError::SignInRequired)
        );
        assert_eq!(fake.requests().len(), 1);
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
            .begin_redirect("https://app.example/callback")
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
        flow.resume_redirect(&begin.continuation)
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
            flow.resume_redirect(&begin.continuation),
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
    async fn sign_in_does_not_replace_credentials_at_the_generation_limit() {
        let fake = FakeOAuthRuntime::new(1_000);
        let mut config = config();
        config.credential_generation = u64::MAX;
        let owner = with_runtime(config, "drive".into(), fake.runtime())
            .expect("connector");
        let begin = owner
            .begin_redirect("https://app.example/callback")
            .await
            .expect("begin");
        fake.push_json(200, token("new-access", None));
        assert_eq!(
            owner
                .claim_redirect(&callback(&begin))
                .expect("claim")
                .await,
            Err(AuthorizationError::Setup)
        );
        let credential = owner.request_credentials(None).await.expect("access");
        assert_eq!(&*credential.token, "opaque-old-access");
        assert_eq!(credential.generation, u64::MAX);
    }

    #[tokio::test]
    async fn selected_redirect_resumes_only_for_the_original_folder() {
        let fake = FakeOAuthRuntime::new(1_000);
        let selected = |drive_id: &str, item_id: &str| {
            let mut config = config();
            config.access = OneDriveAccess::Selected {
                drive_id: drive_id.into(),
                item_id: item_id.into(),
            };
            with_runtime(config, "mount".into(), fake.runtime())
                .expect("selected connector")
        };
        let begin = selected("drive", "folder")
            .begin_redirect("https://app.example/callback")
            .await
            .expect("begin");
        let callback = callback(&begin);

        for (drive, item) in
            [("other-drive", "folder"), ("drive", "other-item")]
        {
            let changed = selected(drive, item);
            assert_eq!(
                changed.resume_redirect(&begin.continuation),
                Err(AuthorizationError::InvalidCallback)
            );
            assert_eq!(
                changed.claim_redirect(&callback).err(),
                Some(AuthorizationError::InvalidCallback)
            );
        }
        assert!(fake.requests().is_empty());

        let resumed = selected("drive", "folder");
        resumed
            .resume_redirect(&begin.continuation)
            .expect("resume for the same folder");
        let mut grant = token("selected-access", None);
        grant["scope"] = json!("Files.SelectedOperations.Selected");
        fake.push_json(200, grant);
        resumed
            .claim_redirect(&callback)
            .expect("claim")
            .await
            .expect("complete sign-in");
        assert_eq!(snapshot(&resumed)["access_token"], "selected-access");
        assert_eq!(fake.requests().len(), 1);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn redirect_completion_replaces_grant_after_concurrent_renewal() {
        let fake = FakeOAuthRuntime::new(1000);
        let owner = connector(&fake);
        let flow = owner.redirect().expect("redirect capability");
        let begin = flow
            .begin_redirect("https://app.example/callback")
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
            .begin_redirect("https://app.example/callback")
            .await
            .expect("begin");
        let copy =
            with_runtime(config(), "other-record".into(), fake.runtime())
                .expect("copy");
        assert_eq!(
            copy.redirect()
                .expect("redirect capability")
                .resume_redirect(&begin.continuation),
            Err(AuthorizationError::InvalidCallback)
        );
        owner.cancel(begin.attempt);
        assert_eq!(
            flow.claim_redirect(&callback(&begin)).err(),
            Some(AuthorizationError::InvalidCallback)
        );
        assert_eq!(
            flow.resume_redirect(&begin.continuation),
            Err(AuthorizationError::InvalidCallback)
        );
        let old = flow
            .begin_redirect("https://app.example/callback")
            .await
            .expect("begin");
        let latest = flow
            .begin_redirect("https://app.example/callback")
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
                .resume_redirect(&latest.continuation),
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
            .begin_redirect("https://app.example/callback")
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
                .begin_redirect("https://app.example/callback")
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
            .begin_redirect("https://app.example/callback")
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

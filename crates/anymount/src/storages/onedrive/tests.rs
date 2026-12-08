use super::*;
use crate::domain::{Authorization, AuthorizationError, CredentialUpdate};
use crate::test_utils::fakeoauth::FakeOAuthRuntime;
use crate::test_utils::mocks::{BytesWriter, FakeWriter};
use futures::{FutureExt, StreamExt};
use serde_json::json;

fn config() -> OneDriveConfig {
    serde_json::from_value(json!({
        "root":"", "endpoint":"https://graph.microsoft.com/v1.0",
        "client_id":"test-public-client", "access_token":"opaque-old-access",
        "refresh_token":"old-refresh", "token_expiry_buffer_secs":0
    }))
    .expect("legacy-compatible configuration")
}
fn connector(fake: &FakeOAuthRuntime) -> OneDriveConnector {
    OneDriveConnector::with_runtime(
        config(),
        "record-one".into(),
        fake.runtime(),
    )
    .expect("session")
}
fn token(access: &str, refresh: Option<&str>) -> serde_json::Value {
    let mut value = json!({"access_token":access,"token_type":"Bearer","expires_in":3600,"scope":"Files.ReadWrite"});
    if let Some(refresh) = refresh {
        value["refresh_token"] = json!(refresh);
    }
    value
}
fn device_code(fake: &FakeOAuthRuntime, code: &str) {
    fake.push_json(200, device_details(code));
}

fn device_details(code: &str) -> serde_json::Value {
    json!({
        "device_code":code, "user_code":"USER",
        "verification_uri":"https://microsoft.com/devicelogin",
        "expires_in":600, "interval":2
    })
}

fn download_metadata(fake: &FakeOAuthRuntime) {
    fake.push_json(
        200,
        json!({
            "@microsoft.graph.downloadUrl":"https://download.example/file"
        }),
    );
}

fn ranged_response(
    fake: &FakeOAuthRuntime,
    status: u16,
    range: &str,
    body: &[u8],
) {
    fake.defer_response()
        .send(
            oauth2::http::Response::builder()
                .status(status)
                .header("Content-Range", range)
                .body(body.to_vec())
                .expect("range fixture"),
        )
        .expect("queued response");
}

fn callback(begin: &crate::domain::RedirectAuthorization) -> String {
    let url =
        url::Url::parse(&begin.authorization_url).expect("authorization URL");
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
fn snapshot(connector: &OneDriveConnector) -> serde_json::Value {
    let update = connector.credential_snapshot(0).expect("credential update");
    let mut snapshot = json!({});
    for field in update.fields {
        if let Some(value) = field.value {
            let target = field
                .path
                .iter()
                .fold(&mut snapshot, |current, key| &mut current[*key]);
            *target = value;
        }
    }
    snapshot
}

fn credential_field<'a>(
    update: &'a CredentialUpdate,
    path: &[&str],
) -> Option<&'a serde_json::Value> {
    update
        .fields
        .iter()
        .find(|field| field.path == path)
        .expect("credential field")
        .value
        .as_ref()
}

#[test]
fn configuration_binding_and_debug_are_safe() {
    let fake = FakeOAuthRuntime::new(1000);
    let connector = connector(&fake);
    let rendered = format!("{:?} {:?}", config(), connector);
    assert!(!rendered.contains("opaque-old-access"));
    assert!(!rendered.contains("old-refresh"));
    let mut malicious = config();
    malicious.endpoint = "https://evil.example/v1.0".into();
    assert!(matches!(
        OneDriveConnector::with_runtime(
            malicious,
            "copy".into(),
            fake.runtime()
        ),
        Err(AuthorizationError::Setup)
    ));
}

#[tokio::test(flavor = "current_thread")]
async fn redirect_survives_navigation_and_replaces_the_whole_grant_once() {
    let fake = FakeOAuthRuntime::new(1000);
    let first = connector(&fake);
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
    let resumed = connector(&fake);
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
    let completion = flow.claim_redirect(&callback).expect("claim callback");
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
    assert_eq!(update["binding"]["client_id"], "test-public-client");
    assert_eq!(
        flow.resume_redirect(&begin.continuation),
        Err(AuthorizationError::InvalidCallback)
    );
    assert_eq!(fake.requests().len(), 1);
    let form =
        String::from_utf8(fake.requests()[0].body.clone()).expect("form");
    assert!(form.contains("code_verifier="));
    assert!(!form.contains("client_secret"));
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
    fake.push_json(200, token("renewed-old-grant", Some("rotated-old-grant")));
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
    let copy = OneDriveConnector::with_runtime(
        config(),
        "other-record".into(),
        fake.runtime(),
    )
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
    fake.push_json(200, token("renewed-old-grant", Some("rotated-old-grant")));
    owner
        .request_credentials(Some(0))
        .await
        .expect("renew before polling claim");
    assert_eq!(completion.await, Err(AuthorizationError::Cancelled));
    assert_eq!(snapshot(&owner)["access_token"], "renewed-old-grant");
    assert_eq!(fake.requests().len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn device_polling_uses_provider_instructions_slowdown_and_typed_outcomes()
{
    for (error, expected) in [
        ("access_denied", AuthorizationError::Declined),
        ("expired_token", AuthorizationError::Expired),
    ] {
        let fake = FakeOAuthRuntime::new(1000);
        let owner = connector(&fake);
        let flow = owner.device().expect("device capability");
        fake.push_json(200, json!({"device_code":"secret-device", "user_code":"SHOW-USER",
            "verification_uri":"https://microsoft.com/devicelogin", "expires_in":600, "interval":2}));
        let instructions = flow.begin_device().await.expect("device begin");
        assert_eq!(
            instructions.verification_uri,
            "https://microsoft.com/devicelogin"
        );
        assert_eq!(instructions.user_code, "SHOW-USER");
        assert!(instructions.verification_uri_complete.is_none());
        assert!(!format!("{instructions:?}").contains("SHOW-USER"));
        fake.push_json(400, json!({"error":"authorization_pending"}));
        fake.push_json(400, json!({"error":"slow_down"}));
        fake.push_json(
            400,
            json!({"error":error,"error_description":"secret-raw-response"}),
        );
        assert_eq!(flow.poll_device(instructions.attempt).await, Err(expected));
        assert!(fake.sleeps().ends_with(&[
            std::time::Duration::from_secs(2),
            std::time::Duration::from_secs(7)
        ]));
        assert!(owner.credential_snapshot(0).is_none());
    }
}

#[tokio::test(flavor = "current_thread")]
async fn dropped_device_poll_can_resume_before_an_exchange() {
    let fake = FakeOAuthRuntime::new(1000);
    let owner = connector(&fake);
    let flow = owner.device().expect("device capability");
    device_code(&fake, "secret-device");
    let attempt = flow.begin_device().await.expect("begin").attempt;

    let mut poll = Box::pin(flow.poll_device(attempt));
    assert!(poll.as_mut().now_or_never().is_none());
    assert_eq!(
        flow.poll_device(attempt).await,
        Err(AuthorizationError::InvalidCallback)
    );
    drop(poll);
    assert_eq!(fake.requests().len(), 1);

    fake.push_json(200, token("new-access", None));
    flow.poll_device(attempt).await.expect("resume");
    assert_eq!(snapshot(&owner)["access_token"], "new-access");
    let requests = fake.requests();
    assert_eq!(requests.len(), 2);
    assert!(
        url::form_urlencoded::parse(&requests[1].body)
            .any(|(name, value)| name == "device_code"
                && value == "secret-device")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn dropped_device_poll_preserves_provider_slowdown() {
    let fake = FakeOAuthRuntime::new(1000);
    let owner = connector(&fake);
    let flow = owner.device().expect("device capability");
    device_code(&fake, "secret-device");
    let attempt = flow.begin_device().await.expect("begin").attempt;

    fake.push_json(400, json!({"error":"slow_down"}));
    let mut poll = Box::pin(flow.poll_device(attempt));
    assert!(poll.as_mut().now_or_never().is_none());
    assert!(poll.as_mut().now_or_never().is_none());
    assert_eq!(fake.requests().len(), 2);
    drop(poll);

    fake.push_json(200, token("new-access", None));
    flow.poll_device(attempt).await.expect("resume");
    assert_eq!(snapshot(&owner)["access_token"], "new-access");
    assert_eq!(fake.requests()[1].body, fake.requests()[2].body);
    assert!(
        fake.sleeps()
            .ends_with(&[std::time::Duration::from_secs(7); 2])
    );
}

#[tokio::test(flavor = "current_thread")]
async fn abandoned_exchange_is_not_replayed_or_allowed_to_clear_a_newer_poll() {
    let fake = FakeOAuthRuntime::new(1000);
    let owner = connector(&fake);
    let flow = owner.device().expect("device capability");
    for supersede in [false, true] {
        device_code(&fake, "secret-device");
        let attempt = flow.begin_device().await.expect("begin").attempt;
        let response = fake.defer_response();
        let mut poll = Box::pin(flow.poll_device(attempt));
        assert!(poll.as_mut().now_or_never().is_none());
        assert!(poll.as_mut().now_or_never().is_none());
        if supersede {
            device_code(&fake, "new-device");
            let latest = flow.begin_device().await.expect("supersede").attempt;
            fake.push_json(200, token("new-access", None));
            let mut newer = Box::pin(flow.poll_device(latest));
            assert!(newer.as_mut().now_or_never().is_none());
            assert_eq!(
                flow.poll_device(attempt).await,
                Err(AuthorizationError::Cancelled)
            );
            owner.cancel(attempt);
            drop(poll);
            assert_eq!(owner.status().stage, "device.polling");
            newer.await.expect("newer poll");
            assert_eq!(snapshot(&owner)["access_token"], "new-access");
        } else {
            drop(poll);
            assert_eq!(
                flow.poll_device(attempt).await,
                Err(AuthorizationError::InvalidCallback)
            );
            assert!(owner.credential_snapshot(0).is_none());
            assert_eq!(fake.requests().len(), 2);
        }
        assert!(response.is_canceled());
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_delayed_device_start_cannot_replace_the_latest_attempt() {
    let fake = FakeOAuthRuntime::new(1000);
    let owner = connector(&fake);
    let flow = owner.device().expect("device capability");
    let response = fake.defer_response();
    let mut stale = Box::pin(flow.begin_device());
    assert!(stale.as_mut().now_or_never().is_none());
    device_code(&fake, "latest-device");
    let latest = flow.begin_device().await.expect("supersede");
    response
        .send(
            oauth2::http::Response::builder()
                .status(200)
                .header("content-type", "application/json")
                .body(
                    serde_json::to_vec(&device_details("stale-device"))
                        .expect("body"),
                )
                .expect("response"),
        )
        .expect("startup still waiting");
    assert_eq!(stale.await.err(), Some(AuthorizationError::Cancelled));
    fake.push_json(200, token("new-access", None));
    flow.poll_device(latest.attempt).await.expect("poll latest");
    assert!(
        url::form_urlencoded::parse(&fake.requests()[2].body).any(
            |(key, value)| key == "device_code" && value == "latest-device"
        )
    );
}

#[tokio::test(flavor = "current_thread")]
async fn device_poll_returns_an_ambiguous_transport_error_without_retrying() {
    let fake = FakeOAuthRuntime::new(1000);
    let owner = connector(&fake);
    let flow = owner.device().expect("device capability");
    device_code(&fake, "secret-device");
    let attempt = flow.begin_device().await.expect("begin").attempt;
    fake.push_error(AuthorizationError::Temporary);

    assert_eq!(
        flow.poll_device(attempt).await,
        Err(AuthorizationError::Temporary)
    );
    assert_eq!(fake.requests().len(), 2);
    assert!(owner.credential_snapshot(0).is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn device_poll_can_be_cancelled_without_clearing_existing_credentials() {
    let fake = FakeOAuthRuntime::new(1000);
    let owner = connector(&fake);
    let flow = owner.device().expect("device capability");
    device_code(&fake, "secret-device");
    let attempt = flow.begin_device().await.expect("begin").attempt;
    let response = fake.defer_response();
    let mut poll = Box::pin(flow.poll_device(attempt));
    assert!(poll.as_mut().now_or_never().is_none());
    assert!(poll.as_mut().now_or_never().is_none());
    owner.cancel(attempt);
    assert_eq!(poll.await, Err(AuthorizationError::Cancelled));
    assert!(response.is_canceled());
    assert_eq!(
        flow.poll_device(attempt).await,
        Err(AuthorizationError::Cancelled)
    );
    assert_eq!(
        &*owner
            .request_credentials(None)
            .await
            .expect("existing credentials")
            .token,
        "opaque-old-access"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn opaque_unknown_expiry_access_only_credentials_need_no_refresh() {
    let fake = FakeOAuthRuntime::new(1000);
    let mut config = config();
    config.refresh_token = None;
    let owner = OneDriveConnector::with_runtime(
        config,
        "legacy".into(),
        fake.runtime(),
    )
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
    let owner = OneDriveConnector::with_runtime(
        config,
        "record".into(),
        fake.runtime(),
    )
    .expect("session");
    assert_eq!(
        &*owner
            .request_credentials(None)
            .await
            .expect("still valid")
            .token,
        "opaque-old-access"
    );
    assert_eq!(crate::domain::Authorization::renewal_error(&owner), None);
    fake.advance(30);
    assert_eq!(
        owner.request_credentials(None).await.err(),
        Some(AuthorizationError::SignInRequired)
    );
    assert_eq!(
        crate::domain::Authorization::renewal_error(&owner),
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
    let owner = OneDriveConnector::with_runtime(
        config,
        "record".into(),
        fake.runtime(),
    )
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
        let owner = OneDriveConnector::with_runtime(
            config,
            "record".into(),
            fake.runtime(),
        )
        .expect("session");
        fake.push_json(400, response);
        let (left, right) = futures::join!(
            owner.request_credentials(None),
            owner.request_credentials(None)
        );
        assert_eq!(left.err(), Some(expected));
        assert_eq!(right.err(), Some(expected));
        assert_eq!(owner.request_credentials(None).await.err(), Some(expected));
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
    let owner = OneDriveConnector::with_runtime(
        config,
        "record".into(),
        fake.runtime(),
    )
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
    let owner = OneDriveConnector::with_runtime(
        config,
        "record".into(),
        fake.runtime(),
    )
    .expect("session");
    let _response = fake.defer_response();
    let worker_owner = owner.clone();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            let mut waiter = Box::pin(worker_owner.request_credentials(None));
            assert!(waiter.as_mut().now_or_never().is_none());
            drop(waiter);
            tokio::task::yield_now().await;
        });
    })
    .join()
    .expect("runtime thread");
    assert_eq!(owner.status().outcome, Some(AuthorizationError::Temporary));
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
async fn abandoned_failed_refresh_is_published_and_requires_explicit_retry() {
    let fake = FakeOAuthRuntime::new(1000);
    let mut config = config();
    config.expires_at = Some(999);
    let owner = OneDriveConnector::with_runtime(
        config,
        "record".into(),
        fake.runtime(),
    )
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
    assert_eq!(owner.status().outcome, Some(AuthorizationError::Temporary));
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
async fn detached_refresh_retains_ownership_until_it_finishes() {
    let fake = FakeOAuthRuntime::new(1000);
    let mut config = config();
    config.expires_at = Some(999);
    let owner = OneDriveConnector::with_runtime(
        config,
        "record".into(),
        fake.runtime(),
    )
    .expect("session");
    let guard = Arc::new(());
    let weak = Arc::downgrade(&guard);
    StorageConnector::retain_ownership(&owner, guard.clone());
    drop(guard);
    let response = fake.defer_response();
    let mut waiter = Box::pin(owner.request_credentials(None));
    assert!(waiter.as_mut().now_or_never().is_none());
    drop(waiter);
    drop(owner);
    tokio::task::yield_now().await;
    assert!(weak.upgrade().is_some());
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
    assert!(weak.upgrade().is_none());
}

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
async fn snapshots_are_non_consuming_and_other_connectors_remain_independent() {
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

#[tokio::test(flavor = "current_thread")]
async fn safe_read_rejection_is_bounded_and_permission_is_not_sign_in() {
    let fake = FakeOAuthRuntime::new(1000);
    let owner = connector(&fake);
    let storage = owner.connect().expect("connect");
    fake.push_json(401, json!({"error":{"code":"InvalidAuthenticationToken"}}));
    fake.push_json(200, token("new", Some("new-refresh")));
    fake.push_json(401, json!({"error":{"code":"InvalidAuthenticationToken"}}));
    assert!(matches!(
        storage.read_dir(StoragePath::root()).await,
        Err(ReadDirError::Authorization(
            AuthorizationError::SignInRequired
        ))
    ));
    assert_eq!(fake.requests().len(), 3);
    assert!(matches!(
        storage.read_dir(StoragePath::root()).await,
        Err(ReadDirError::Authorization(
            AuthorizationError::SignInRequired
        ))
    ));
    assert_eq!(
        fake.requests().len(),
        3,
        "rejected generation stays rejected"
    );
    let storage = connector(&fake)
        .connect()
        .expect("independent usable grant");
    fake.push_json(
        403,
        json!({"error":{"message":"secret-provider-response"}}),
    );
    assert!(matches!(
        storage.read_dir(StoragePath::root()).await,
        Err(ReadDirError::PermissionDenied)
    ));
    assert_eq!(fake.requests().len(), 4);
    fake.push_error(AuthorizationError::Temporary);
    let error = storage
        .read_dir(StoragePath::root())
        .await
        .err()
        .expect("temporary error");
    assert!(matches!(
        error,
        ReadDirError::Authorization(AuthorizationError::Temporary)
    ));
    assert!(!format!("{error:?}").contains("secret-provider-response"));
}

#[tokio::test(flavor = "current_thread")]
async fn directory_normalizes_backslashes_only_in_the_configured_root() {
    let fake = FakeOAuthRuntime::new(1000);
    let mut config = config();
    config.root = PathBuf::from(r"Docs\Reports 2026");
    let owner = OneDriveConnector::with_runtime(
        config,
        "record-one".into(),
        fake.runtime(),
    )
    .expect("session");
    let storage = owner.connect().expect("connect");
    let path = PathBuf::from(r"sub\folder");
    let logical = if std::path::is_separator('\\') {
        "sub/folder"
    } else {
        "sub%5Cfolder"
    };
    fake.push_json(200, json!({"value":[]}));
    let _ = storage
        .read_dir(StoragePath::try_from(path).expect("path"))
        .await
        .expect("directory");
    assert_eq!(
        fake.requests()[0].url,
        format!(
            "https://graph.microsoft.com/v1.0/me/drive/root:/Docs/Reports%202026/{logical}:/children"
        )
    );
}

#[tokio::test(flavor = "current_thread")]
async fn directory_fetches_continuations_only_when_consumed() {
    let fake = FakeOAuthRuntime::new(1000);
    let storage = connector(&fake).connect().expect("connect");
    fake.push_json(200, json!({"value":[{"name":"first"}],"@odata.nextLink":"https://graph.microsoft.com/v1.0/next"}));
    fake.push_json(200, json!({"value":[{"name":"second"}]}));
    let mut entries = storage
        .read_dir(StoragePath::root())
        .await
        .expect("directory");
    assert_eq!(fake.requests().len(), 1);
    assert_eq!(
        entries
            .next()
            .await
            .expect("first")
            .expect("entry")
            .file_name(),
        "first"
    );
    assert_eq!(fake.requests().len(), 1);
    assert_eq!(
        entries
            .next()
            .await
            .expect("second")
            .expect("entry")
            .file_name(),
        "second"
    );
    assert_eq!(fake.requests().len(), 2);
    assert!(entries.next().await.is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn directory_rejects_untrusted_continuations_without_sending_credentials()
{
    let fake = FakeOAuthRuntime::new(1000);
    let storage = connector(&fake).connect().expect("connect");
    fake.push_json(200, json!({"value":[],"@odata.nextLink":"https://graph.microsoft.com.evil/v1.0/next"}));
    let mut entries = storage
        .read_dir(StoragePath::root())
        .await
        .expect("directory");
    assert!(matches!(
        entries.next().await,
        Some(Err(ReadDirError::Authorization(AuthorizationError::Setup)))
    ));
    assert_eq!(fake.requests().len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn browser_compatible_downloads_use_metadata_and_never_forward_bearer_tokens()
 {
    let fake = FakeOAuthRuntime::new(1000);
    let owner = connector(&fake);
    let storage = owner.connect().expect("connect");
    fake.push_json(200, json!({"@microsoft.graph.downloadUrl":"https://download.example/secret?ticket=secret-ticket"}));
    ranged_response(&fake, 206, "bytes 4-6/7", b"abc");
    let mut writer = BytesWriter::default();
    assert_eq!(
        storage
            .read_file_at(
                StoragePath::try_from(PathBuf::from("file")).expect("path"),
                &mut writer,
                4..7
            )
            .await
            .expect("read"),
        3
    );
    let requests = fake.requests();
    assert!(!requests[0].url.ends_with("/content"));
    assert!(
        requests[0]
            .headers
            .iter()
            .any(|(name, _)| name == "authorization")
    );
    assert!(
        !requests[1]
            .headers
            .iter()
            .any(|(name, _)| name == "authorization")
    );
    assert!(
        requests[1]
            .headers
            .iter()
            .any(|(name, value)| name == "range" && value == "bytes=4-6")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn expired_download_url_is_refreshed_once_and_errors_are_redacted() {
    let fake = FakeOAuthRuntime::new(1000);
    let storage = connector(&fake).connect().expect("connect");
    fake.push_json(200, json!({"@microsoft.graph.downloadUrl":"https://download.example/old?secret=first"}));
    fake.push_body(403, b"secret response".to_vec());
    fake.push_json(200, json!({"@microsoft.graph.downloadUrl":"https://download.example/new?secret=second"}));
    fake.push_body(403, b"secret response".to_vec());
    let mut writer = BytesWriter::default();
    let error = storage
        .read_file_at(StoragePath::root(), &mut writer, 0..4)
        .await
        .expect_err("rejected");
    assert!(matches!(error, ReadFileAtError::PermissionDenied));
    assert!(!format!("{error:?}").contains("secret"));
    assert_eq!(fake.requests().len(), 4);
    assert!(
        fake.requests()[1]
            .headers
            .iter()
            .all(|(name, _)| name != "authorization")
    );
    assert!(
        fake.requests()[3]
            .headers
            .iter()
            .all(|(name, _)| name != "authorization")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn expired_download_url_can_be_replaced() {
    let fake = FakeOAuthRuntime::new(1000);
    let storage = connector(&fake).connect().expect("connect");
    fake.push_json(
        200,
        json!({"@microsoft.graph.downloadUrl":"https://download.example/old"}),
    );
    fake.push_body(401, b"expired".to_vec());
    fake.push_json(
        200,
        json!({"@microsoft.graph.downloadUrl":"https://download.example/new"}),
    );
    ranged_response(&fake, 206, "bytes 0-2/3", b"abc");
    let mut writer = FakeWriter::new();
    assert_eq!(
        storage
            .read_file_at(StoragePath::root(), &mut writer, 0..3)
            .await
            .expect("read"),
        3
    );
    assert_eq!(writer.flat_bytes(), b"abc");
    assert_eq!(fake.requests().len(), 4);
}

#[tokio::test(flavor = "current_thread")]
async fn range_eof_prefix_and_oversized_partial_response() {
    for (status, data, expected) in [
        (416, b"error".as_slice(), Some(Vec::new())),
        (200, b"abcdef".as_slice(), Some(b"abc".to_vec())),
        (206, b"abcdef".as_slice(), None),
    ] {
        let fake = FakeOAuthRuntime::new(1000);
        let storage = connector(&fake).connect().expect("connect");
        fake.push_json(200, json!({"@microsoft.graph.downloadUrl":"https://download.example/file"}));
        fake.push_body(status, data.to_vec());
        let mut writer = FakeWriter::new();
        let result = storage
            .read_file_at(StoragePath::root(), &mut writer, 0..3)
            .await;
        if let Some(expected) = expected {
            assert_eq!(result.expect("read"), expected.len() as u64);
            assert_eq!(writer.flat_bytes(), expected);
        } else {
            assert!(result.is_err());
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn range_resumes_short_partials_and_stops_at_confirmed_eof() {
    let fake = FakeOAuthRuntime::new(1000);
    let storage = connector(&fake).connect().expect("connect");
    download_metadata(&fake);
    ranged_response(&fake, 206, "bytes 2-3/7", b"cd");
    ranged_response(&fake, 206, "bytes 4-4/7", b"e");
    ranged_response(&fake, 206, "bytes 5-6/7", b"fg");
    let mut writer = FakeWriter::new();
    assert_eq!(
        storage
            .read_file_at(StoragePath::root(), &mut writer, 2..9)
            .await
            .expect("range"),
        5
    );
    assert_eq!(writer.flat_bytes(), b"cdefg");
    let requests = fake.requests();
    assert_eq!(requests.len(), 4);
    for (request, expected) in
        requests[1..]
            .iter()
            .zip(["bytes=2-8", "bytes=4-8", "bytes=5-8"])
    {
        assert!(
            request
                .headers
                .iter()
                .any(|(name, value)| { name == "range" && value == expected })
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn range_stops_at_eof_and_rejects_a_partial_without_range_evidence() {
    for missing_range in [true, false] {
        let fake = FakeOAuthRuntime::new(1000);
        let storage = connector(&fake).connect().expect("connect");
        download_metadata(&fake);
        ranged_response(&fake, 206, "bytes 2-3/*", b"cd");
        if missing_range {
            fake.push_body(206, b"ef".to_vec());
        } else {
            ranged_response(&fake, 416, "bytes */4", b"diagnostic");
        }
        let mut writer = FakeWriter::new();
        let result = storage
            .read_file_at(StoragePath::root(), &mut writer, 2..6)
            .await;
        if missing_range {
            assert!(result.is_err());
        } else {
            assert_eq!(result.expect("range"), 2);
        }
        assert_eq!(writer.flat_bytes(), b"cd");
        assert_eq!(fake.requests().len(), 3);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn range_rejects_inconsistent_headers_and_bodies_without_writing() {
    for (status, range, body) in [
        (206, "bytes 1-3/7", b"bcd".as_slice()),
        (206, "bytes 2-3/3", b"cd".as_slice()),
        (206, "bytes 2-4/7", b"cde".as_slice()),
        (206, "bytes 2-3/7", b"c".as_slice()),
        (206, "bytes 2-3/7", b"".as_slice()),
        (206, "bytes 2-2/7", b"cd".as_slice()),
        (416, "bytes */7", b"diagnostic".as_slice()),
    ] {
        let fake = FakeOAuthRuntime::new(1000);
        let storage = connector(&fake).connect().expect("connect");
        download_metadata(&fake);
        ranged_response(&fake, status, range, body);
        let mut writer = FakeWriter::new();
        assert!(
            storage
                .read_file_at(StoragePath::root(), &mut writer, 2..4)
                .await
                .is_err()
        );
        assert!(writer.flat_bytes().is_empty());
        assert_eq!(fake.requests().len(), 2);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn ignored_range_returns_large_prefix_from_one_response() {
    let size = crate::domain::MAX_READ_FILE_AT_RANGE_SIZE + 1;
    for length in [size - 1, size, size + 1] {
        let fake = FakeOAuthRuntime::new(1000);
        let storage = connector(&fake).connect().expect("connect");
        fake.push_json(200, json!({"@microsoft.graph.downloadUrl":"https://download.example/file"}));
        let data: Vec<u8> = (0..length).map(|i| (i % 251) as u8).collect();
        fake.push_body(200, data.clone());
        let mut writer = FakeWriter::new();
        let count = storage
            .read_file_at(StoragePath::root(), &mut writer, 0..size as u64)
            .await
            .expect("prefix");
        assert_eq!(count, length.min(size) as u64);
        assert_eq!(writer.flat_bytes(), &data[..length.min(size)]);
        assert_eq!(fake.requests().len(), 2);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn ignored_nonzero_range_does_not_write_to_sink() {
    let fake = FakeOAuthRuntime::new(1000);
    let storage = connector(&fake).connect().expect("connect");
    fake.push_json(
        200,
        json!({"@microsoft.graph.downloadUrl":"https://download.example/file"}),
    );
    fake.push_body(200, b"abcdef".to_vec());
    let mut writer = FakeWriter::new();
    assert!(
        storage
            .read_file_at(StoragePath::root(), &mut writer, 1..4)
            .await
            .is_err()
    );
    assert!(writer.flat_bytes().is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn range_reads_honor_pending_partial_writes_and_current_position() {
    let fake = FakeOAuthRuntime::new(1000);
    let storage = connector(&fake).connect().expect("connection");
    fake.push_json(
        200,
        json!({"@microsoft.graph.downloadUrl":"https://download.example/file"}),
    );
    ranged_response(&fake, 206, "bytes 2-5/6", b"2345");
    let mut writer = FakeWriter::new();
    writer.bytes.extend_from_slice(b"prefix:");
    writer.max_write = 1;
    writer.pending = true;
    let count = storage
        .read_file_at(
            StoragePath::try_from(PathBuf::from("file")).expect("path"),
            &mut writer,
            2..6,
        )
        .await
        .expect("range");
    assert_eq!(count, 4);
    assert_eq!(writer.flat_bytes(), b"prefix:2345");
    assert_eq!(writer.pending_polls, 4);
    assert_eq!((writer.flushes, writer.closes), (0, 0));
}

#[tokio::test(flavor = "current_thread")]
async fn range_reads_forward_sink_io_errors_and_zero_writes() {
    for zero in [false, true] {
        let fake = FakeOAuthRuntime::new(1000);
        let storage = connector(&fake).connect().expect("connection");
        fake.push_json(200, json!({"@microsoft.graph.downloadUrl":"https://download.example/file"}));
        ranged_response(&fake, 206, "bytes 2-5/6", b"2345");
        let mut writer = FakeWriter::new();
        writer.pending = true;
        writer.max_write = 1;
        let expected = if zero {
            writer.zero_after = Some(2);
            std::io::ErrorKind::WriteZero
        } else {
            writer.fail_after = Some(2);
            std::io::ErrorKind::PermissionDenied
        };
        let error = storage
            .read_file_at(
                StoragePath::try_from(PathBuf::from("file")).expect("path"),
                &mut writer,
                2..6,
            )
            .await
            .expect_err("sink failure");
        let ReadFileAtError::Write(error) = error else {
            panic!("expected sink I/O error")
        };
        assert_eq!(error.kind(), expected);
        assert_eq!(writer.flat_bytes(), b"23");
        assert_eq!((writer.flushes, writer.closes), (0, 0));
    }
}

#[tokio::test(flavor = "current_thread")]
async fn failed_recovery_never_reuses_the_rejected_unexpired_token() {
    let fake = FakeOAuthRuntime::new(1000);
    let owner = connector(&fake);
    let storage = owner.connect().expect("connection");
    fake.push_json(401, json!({"error":{"code":"InvalidAuthenticationToken"}}));
    fake.push_json(400, json!({"error":"invalid_grant"}));
    for _ in 0..2 {
        assert!(matches!(
            storage.read_dir(StoragePath::root()).await,
            Err(ReadDirError::Authorization(
                AuthorizationError::SignInRequired
            ))
        ));
    }
    assert_eq!(fake.requests().len(), 2);
}

#[tokio::test(flavor = "current_thread")]
async fn temporary_renewal_failure_recovers_only_after_host_retry() {
    let fake = FakeOAuthRuntime::new(1000);
    let owner = connector(&fake);
    let storage = owner.connect().expect("connection");
    fake.push_json(401, json!({}));
    fake.push_json(503, json!({"error":"temporarily_unavailable"}));
    for _ in 0..2 {
        assert!(matches!(
            storage.read_dir(StoragePath::root()).await,
            Err(ReadDirError::Authorization(AuthorizationError::Temporary))
        ));
    }
    assert_eq!(fake.requests().len(), 2);
    assert!(crate::domain::Authorization::retry_renewal(&owner));
    fake.push_json(200, token("recovered-access", Some("recovered-refresh")));
    fake.push_json(200, json!({"value":[]}));
    let _ = storage
        .read_dir(StoragePath::root())
        .await
        .expect("recovered read");
    assert_eq!(snapshot(&owner)["refresh_token"], "recovered-refresh");
    assert_eq!(fake.requests().len(), 4);
    assert!(!owner.retry_renewal());
}

use super::*;
use crate::storages::onedrive::FakeOAuthRuntime;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use wasm_bindgen_test::wasm_bindgen_test;

fn config_json(access_token: Option<&str>) -> String {
    json!({
        "type": "onedrive",
        "root": "",
        "endpoint": "https://graph.microsoft.com/v1.0",
        "client_id": "browser-public-client",
        "access_token": access_token,
    })
    .to_string()
}

fn push_partial(fake: &FakeOAuthRuntime, bytes: &[u8]) {
    fake.defer_response()
        .send(
            oauth2::http::Response::builder()
                .status(206)
                .header(
                    "Content-Range",
                    format!("bytes 0-{}/{}", bytes.len() - 1, bytes.len()),
                )
                .body(bytes.to_vec())
                .expect("partial response"),
        )
        .expect("queue partial download");
}

fn parse_json(value: &str) -> Value {
    serde_json::from_str(value).expect("valid host JSON")
}

fn error_name(error: JsValue) -> String {
    error.unchecked_into::<js_sys::Error>().name().into()
}

fn ensure_temporary_storage() {
    let global = js_sys::global();
    let location =
        js_sys::Reflect::get(&global, &JsValue::from_str("location"))
            .expect("location property");
    if location.is_null() || location.is_undefined() {
        let location =
            Function::new_no_args("return {href: 'https://host.example/'}")
                .call0(&JsValue::UNDEFINED)
                .expect("test location");
        js_sys::Reflect::set(
            &global,
            &JsValue::from_str("location"),
            &location,
        )
        .expect("install location");
        let history = Function::new_no_args(
            "return {state: null, replaceState: (_state, _title, url) => { globalThis.location.href = url; }}",
        )
        .call0(&JsValue::UNDEFINED)
        .expect("test history");
        js_sys::Reflect::set(&global, &JsValue::from_str("history"), &history)
            .expect("install history");
    }
    let existing =
        js_sys::Reflect::get(&global, &JsValue::from_str("sessionStorage"))
            .expect("temporary storage property");
    if existing.is_null() || existing.is_undefined() {
        let storage = Function::new_no_args(
            "const entries = new Map(); return {
                getItem: key => entries.get(key) ?? null,
                setItem: (key, value) => entries.set(key, value),
                removeItem: key => entries.delete(key)
            };",
        )
        .call0(&JsValue::UNDEFINED)
        .expect("test storage");
        js_sys::Reflect::set(
            &global,
            &JsValue::from_str("sessionStorage"),
            &storage,
        )
        .expect("install temporary storage");
    }
}

fn fake_api(
    fake: &FakeOAuthRuntime,
    access_token: Option<&str>,
) -> OneDriveBrowserApi {
    ensure_temporary_storage();
    let config =
        serde_json::from_str(&config_json(access_token)).expect("config");
    let connector = fake
        .connector(config, "saved-record".into())
        .expect("session");
    OneDriveBrowserApi::from_connector(connector)
}

fn attempt(instructions: &Value) -> &str {
    instructions["attempt"].as_str().expect("attempt handle")
}

fn credential_field<'a>(update: &'a Value, path: &[&str]) -> &'a Value {
    update["fields"]
        .as_array()
        .expect("credential fields")
        .iter()
        .find(|field| field["path"] == json!(path))
        .expect("credential field")
}

fn field<'a>(update: &'a Value, path: &[&str]) -> &'a Value {
    credential_field(update, path)
        .get("value")
        .expect("field value")
}

fn callback(redirect: &Value) -> String {
    let url = url::Url::parse(
        redirect["authorization_url"]
            .as_str()
            .expect("authorization URL"),
    )
    .expect("URL");
    let state = url
        .query_pairs()
        .find(|(key, _)| key == "state")
        .expect("state")
        .1
        .into_owned();
    let mut callback =
        url::Url::parse("https://host.example/callback").expect("callback");
    callback
        .query_pairs_mut()
        .append_pair("state", &state)
        .append_pair("code", "code-sentinel");
    let callback = callback.to_string();
    let location =
        js_sys::Reflect::get(&js_sys::global(), &JsValue::from_str("location"))
            .expect("location");
    js_sys::Reflect::set(
        &location,
        &JsValue::from_str("href"),
        &JsValue::from_str(&callback),
    )
    .expect("navigate to callback");
    callback
}

async fn sign_in(
    api: &OneDriveBrowserApi,
    fake: &FakeOAuthRuntime,
    token: &str,
) {
    let redirect = parse_json(
        &api.begin_redirect("https://host.example/callback")
            .await
            .expect("begin"),
    );
    fake.push_json(
        200,
        json!({
            "access_token": token,
            "token_type": "Bearer",
            "refresh_token": "refresh-sentinel",
            "expires_in": 3600,
            "scope": "Files.ReadWrite offline_access",
        }),
    );
    api.complete_redirect(&callback(&redirect))
        .await
        .expect("complete");
}

async fn renew(api: &OneDriveBrowserApi, fake: &FakeOAuthRuntime, token: &str) {
    let generation = api.connector.status().generation;
    fake.push_json(
        200,
        json!({
            "access_token": token,
            "refresh_token": "new-refresh",
            "token_type": "Bearer",
            "expires_in": 3600,
        }),
    );
    api.connector
        .request_credentials(Some(generation))
        .await
        .expect("renew");
}

fn refresh_response(token: &str) -> oauth2::HttpResponse {
    oauth2::http::Response::builder()
        .status(200)
        .header("content-type", "application/json")
        .body(
            serde_json::to_vec(&json!({
                "access_token": token,
                "refresh_token": "rotated-refresh",
                "token_type": "Bearer",
                "expires_in": 3600,
            }))
            .expect("encode refresh response"),
        )
        .expect("refresh response")
}

async fn observed_save(snapshot: oneshot::Receiver<Value>) -> Value {
    let deadline = TimeoutFuture::new(2_000);
    futures::pin_mut!(deadline);
    match select(snapshot, deadline).await {
        Either::Left((snapshot, _)) => snapshot.expect("save snapshot"),
        Either::Right(_) => panic!("automatic save did not run"),
    }
}

#[wasm_bindgen_test]
fn constructor_accepts_legacy_opaque_credentials_without_exposing_them() {
    let api = OneDriveBrowserApi::new(
        &config_json(Some("opaque-sentinel-token")),
        "saved-record".into(),
    )
    .expect("valid legacy config");
    api.connect().expect("opaque token connects");
    assert!(api.pending_update().expect("pending state").is_none());
    assert_eq!(
        parse_json(&api.save_status().expect("save status"))["state"],
        "clean"
    );
    let debug = format!("{api:?}");
    assert!(debug.contains("OneDriveBrowserApi"));
    assert!(!debug.contains("opaque-sentinel-token"));
    api.disconnect();
    assert_eq!(
        error_name(api.connected_storage().err().expect("disconnected")),
        "DisconnectedError"
    );
}

#[wasm_bindgen_test]
fn constructor_rejects_invalid_configuration_without_echoing_input() {
    let error = OneDriveBrowserApi::new(
        "{secret-sentinel-invalid-json",
        "saved-record".into(),
    )
    .expect_err("invalid config");
    let error: js_sys::Error = error.unchecked_into();
    assert_eq!(error.name(), "SetupError");
    assert!(!String::from(error.message()).contains("secret-sentinel"));
}

#[wasm_bindgen_test]
async fn disconnected_and_invalid_reads_do_not_start_authorization() {
    let api = OneDriveBrowserApi::new(
        &config_json(Some("opaque-token")),
        "saved-record".into(),
    )
    .expect("valid config");
    assert_eq!(
        error_name(api.read_dir("").await.expect_err("disconnected")),
        "DisconnectedError"
    );
    api.connect().expect("connect");
    assert_eq!(
        error_name(api.read_dir("../outside").await.expect_err("invalid path")),
        "InvalidPathError"
    );
    assert_eq!(
        error_name(
            api.read_file("file", 0, 65_537)
                .await
                .expect_err("large range")
        ),
        "RangeError"
    );
    assert_eq!(
        error_name(
            api.read_file("file", u64::MAX, 1)
                .await
                .expect_err("overflow")
        ),
        "RangeError"
    );
    assert!(api.pending_update().expect("pending state").is_none());
}

#[wasm_bindgen_test]
fn authorization_errors_preserve_actionable_names() {
    for (error, name) in [
        (AuthorizationError::Temporary, "TemporaryError"),
        (AuthorizationError::Setup, "SetupError"),
        (AuthorizationError::SignInRequired, "SignInRequiredError"),
        (
            AuthorizationError::PermissionDenied,
            "PermissionDeniedError",
        ),
        (AuthorizationError::Declined, "DeclinedError"),
        (AuthorizationError::Expired, "ExpiredError"),
        (AuthorizationError::Cancelled, "CancelledError"),
        (AuthorizationError::InvalidCallback, "InvalidCallbackError"),
    ] {
        assert_eq!(error_name(authorization_error(error)), name);
    }
}

#[wasm_bindgen_test]
async fn redirect_survives_navigation_and_reads_share_the_authorized_provider()
{
    let fake = FakeOAuthRuntime::new(1_700_000_000);
    let before_navigation = fake_api(&fake, None);
    let redirect = parse_json(
        &before_navigation
            .begin_redirect("https://host.example/callback")
            .await
            .expect("begin redirect"),
    );
    assert!(redirect.get("continuation").is_none());
    let callback_url = callback(&redirect);
    drop(before_navigation);

    let api = fake_api(&fake, None);
    api.resume_redirect().expect("resume after navigation");
    fake.push_json(
        200,
        json!({
            "access_token": "authorized-sentinel",
            "refresh_token": "rotated-sentinel",
            "token_type": "Bearer",
            "expires_in": 3600,
            "scope": "Files.ReadWrite offline_access",
        }),
    );
    api.complete_redirect(&callback_url)
        .await
        .expect("complete redirect");
    assert_eq!(
        error_name(
            api.complete_redirect(&callback_url)
                .await
                .expect_err("replay")
        ),
        "InvalidCallbackError"
    );
    api.connect().expect("connect authorized session");
    fake.push_json(
        200,
        json!({
            "value": [{"name": "note.bin", "size": 3, "file": {}}],
        }),
    );
    let entries = parse_json(&api.read_dir("").await.expect("directory"));
    assert_eq!(entries[0]["name"], "note.bin");
    assert_eq!(entries[0]["size"], 3);
    assert_eq!(entries[0]["is_dir"], false);
    fake.push_json(200, json!({
        "@microsoft.graph.downloadUrl": "https://download.example/note?secret=download-sentinel",
    }));
    push_partial(&fake, &[0, 255, 42]);
    assert_eq!(
        api.read_file("note.bin", 0, 3).await.expect("binary read"),
        [0, 255, 42]
    );
    let requests = fake.requests();
    assert_eq!(requests.len(), 4);
    assert!(requests[0].url.contains("/token"));
    assert!(requests[1].url.ends_with("/children"));
    assert!(requests[1].headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("authorization")
            && value == "Bearer authorized-sentinel"
    }));
    assert!(!requests[2].url.contains("/content"));
    assert!(requests[3].url.starts_with("https://download.example/"));
    assert!(
        !requests[3]
            .headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("authorization"))
    );
    let pending =
        parse_json(&api.pending_update().expect("snapshot").expect("unsaved"));
    assert_eq!(pending["storage_type"], "onedrive");
    assert!(pending.get("config").is_none());
    assert_eq!(field(&pending, &["access_token"]), "authorized-sentinel");
    assert_eq!(
        parse_json(&api.save_status().expect("status"))["state"],
        "pending"
    );
}

#[wasm_bindgen_test]
async fn redirect_cancel_and_mismatched_callbacks_do_not_exchange_codes() {
    let fake = FakeOAuthRuntime::new(1_700_000_000);
    let api = fake_api(&fake, None);
    let redirect = parse_json(
        &api.begin_redirect("https://host.example/callback")
            .await
            .expect("begin"),
    );
    let wrong_callback =
        "https://host.example/callback?state=wrong&code=secret-code";
    assert_eq!(
        error_name(
            api.complete_redirect(wrong_callback)
                .await
                .expect_err("state mismatch")
        ),
        "InvalidCallbackError"
    );
    api.cancel(attempt(&redirect)).expect("cancel");
    let error = error_name(
        api.complete_redirect(&callback(&redirect))
            .await
            .expect_err("cancelled callback"),
    );
    assert!(error == "CancelledError" || error == "InvalidCallbackError");
    assert!(fake.requests().is_empty());
    assert!(api.pending_update().expect("pending").is_none());
}

#[wasm_bindgen_test]
async fn independent_save_failure_keeps_credentials_usable_and_retryable() {
    let fake = FakeOAuthRuntime::new(1_700_000_000);
    let api = fake_api(&fake, None);
    sign_in(&api, &fake, "usable-token").await;
    api.connect().expect("connect");
    let failing = Function::new_no_args(
        "return Promise.reject(new Error('secret-host-failure'))",
    );
    let error = api.save_pending(failing).await.expect_err("save fails");
    let error: js_sys::Error = error.unchecked_into();
    assert_eq!(error.name(), "HostSaveError");
    assert!(!String::from(error.message()).contains("secret-host-failure"));
    assert_eq!(
        parse_json(&api.save_status().expect("status"))["state"],
        "failed"
    );
    fake.push_json(200, json!({"value": []}));
    assert_eq!(
        parse_json(&api.read_dir("").await.expect("read despite save failure")),
        json!([])
    );
    let saved = Rc::new(RefCell::new(Vec::new()));
    let captured = saved.clone();
    let callback =
        Closure::<dyn FnMut(String) -> JsValue>::new(move |encoded: String| {
            captured.borrow_mut().push(parse_json(&encoded));
            Promise::resolve(&JsValue::UNDEFINED).into()
        });
    api.save_pending(callback.as_ref().unchecked_ref::<Function>().clone())
        .await
        .expect("retry save");
    assert_eq!(saved.borrow().len(), 1);
    assert_eq!(field(&saved.borrow()[0], &["access_token"]), "usable-token");
    assert!(api.pending_update().expect("pending").is_none());
    assert_eq!(
        parse_json(&api.save_status().expect("status"))["state"],
        "saved"
    );
    assert_eq!(
        fake.requests()
            .iter()
            .filter(|request| request.url.contains("/token"))
            .count(),
        1
    );
}

#[wasm_bindgen_test]
async fn delayed_saves_do_not_gate_reads_and_follow_the_latest_generation() {
    let fake = FakeOAuthRuntime::new(1_700_000_000);
    let api = fake_api(&fake, None);
    sign_in(&api, &fake, "first-token").await;
    api.connect().expect("connect");
    let resolve = Rc::new(RefCell::new(None::<Function>));
    let resolve_slot = resolve.clone();
    let deferred = Promise::new(&mut move |resolve, _reject| {
        *resolve_slot.borrow_mut() = Some(resolve);
    });
    let saves = Rc::new(RefCell::new(Vec::new()));
    let captured = saves.clone();
    let callback =
        Closure::<dyn FnMut(String) -> JsValue>::new(move |encoded: String| {
            let mut saved = captured.borrow_mut();
            saved.push(parse_json(&encoded));
            if saved.len() == 1 {
                deferred.clone().into()
            } else {
                Promise::resolve(&JsValue::UNDEFINED).into()
            }
        });
    let save =
        api.save_pending(callback.as_ref().unchecked_ref::<Function>().clone());
    futures::pin_mut!(save);
    assert!(futures::poll!(save.as_mut()).is_pending());
    JsFuture::from(Promise::resolve(&JsValue::UNDEFINED))
        .await
        .expect("start save task");
    assert_eq!(saves.borrow().len(), 1);
    fake.push_json(200, json!({"value": []}));
    api.read_dir("").await.expect("read while saving");

    renew(&api, &fake, "newer-token").await;
    let newest = parse_json(
        &api.pending_update()
            .expect("snapshot")
            .expect("newest pending"),
    );
    assert_eq!(field(&newest, &["access_token"]), "newer-token");
    assert_eq!(
        parse_json(&api.save_status().expect("status")),
        json!({"state":"pending", "generation": newest["generation"]}),
    );
    let other_calls = Rc::new(Cell::new(0));
    let calls = other_calls.clone();
    let other_callback =
        Closure::<dyn FnMut(String) -> JsValue>::new(move |_| {
            calls.set(calls.get() + 1);
            Promise::resolve(&JsValue::UNDEFINED).into()
        });
    let other_save = api.save_pending(
        other_callback.as_ref().unchecked_ref::<Function>().clone(),
    );
    futures::pin_mut!(other_save);
    assert!(futures::poll!(other_save.as_mut()).is_pending());
    JsFuture::from(Promise::resolve(&JsValue::UNDEFINED))
        .await
        .expect("start queued save task");
    assert_eq!(other_calls.get(), 0);
    fake.push_json(200, json!({"value": []}));
    api.read_dir("")
        .await
        .expect("read latest credentials while save blocked");
    resolve
        .borrow()
        .as_ref()
        .expect("resolver")
        .call0(&JsValue::UNDEFINED)
        .expect("resolve save");
    save.await.expect("save latest generation");
    other_save
        .await
        .expect("concurrent save observes clean state");
    let saved = saves.borrow();
    assert_eq!(saved.len(), 2);
    assert!(saved[0]["generation"].as_u64() < saved[1]["generation"].as_u64());
    assert_eq!(field(&saved[1], &["access_token"]), "newer-token");
    assert_eq!(other_calls.get(), 0);
    assert!(api.pending_update().expect("pending").is_none());
    assert_eq!(
        parse_json(&api.save_status().expect("status")),
        json!({"state":"saved", "generation": newest["generation"]}),
    );
}

#[wasm_bindgen_test]
async fn browser_storage_errors_preserve_temporary_and_permission_outcomes() {
    let fake = FakeOAuthRuntime::new(1_700_000_000);
    let api = fake_api(&fake, Some("opaque-token"));
    api.connect().expect("connect");
    fake.push_json(503, json!({"error": {"message": "secret-response"}}));
    assert_eq!(
        error_name(api.read_dir("").await.expect_err("temporary")),
        "TemporaryError"
    );
    fake.push_json(403, json!({"error": {"code": "accessDenied"}}));
    assert_eq!(
        error_name(api.read_dir("").await.expect_err("permission")),
        "PermissionDeniedError"
    );
    assert_eq!(fake.requests().len(), 2);
    assert!(api.pending_update().expect("pending").is_none());
}

#[wasm_bindgen_test]
async fn denied_file_does_not_disconnect_mounted_onedrive() {
    let fake = FakeOAuthRuntime::new(1_700_000_000);
    let api = fake_api(&fake, Some("opaque-token"));
    let driver = crate::drivers::browser::BrowserDriverApi::new();
    assert_eq!(
        error_name(
            driver
                .mount_onedrive("drive".into(), "drive".into(), &api)
                .expect_err("configured mount requires a writer"),
        ),
        "HostSaveError",
    );
    api.set_save_callback(Function::new_no_args("return Promise.resolve()"))
        .expect("register writer");
    driver
        .mount_onedrive("drive".into(), "drive".into(), &api)
        .expect("mount");
    let error = driver
        .read_text("drive".into(), "../outside".into())
        .await
        .expect_err("invalid path");
    let error: js_sys::Error = error.unchecked_into();
    assert_eq!(error.name(), "InvalidPathError");
    assert_eq!(error.message(), "invalid storage path");
    assert!(fake.requests().is_empty());
    fake.push_json(403, json!({"error": {"code": "accessDenied"}}));
    assert_eq!(
        error_name(
            driver
                .read_text("drive".into(), "denied".into())
                .await
                .expect_err("denied")
        ),
        "PermissionDeniedError"
    );
    assert!(driver.is_connected("drive".into()).expect("status"));
    fake.push_json(200, json!({"@microsoft.graph.downloadUrl": "https://download.example/sibling"}));
    push_partial(&fake, b"readable");
    assert_eq!(
        driver
            .read_text("drive".into(), "sibling".into())
            .await
            .expect("sibling"),
        "readable"
    );
    fake.push_json(503, json!({"error": {"message": "secret"}}));
    assert_eq!(
        error_name(
            driver
                .read_text("drive".into(), "sibling".into())
                .await
                .expect_err("temporary")
        ),
        "TemporaryError"
    );
    api.connect().expect("connect direct API");
    fake.push_json(403, json!({"error": {"code": "accessDenied"}}));
    assert_eq!(
        error_name(api.read_file("denied", 0, 32).await.expect_err("denied")),
        "PermissionDeniedError"
    );
    fake.push_json(200, json!({"@microsoft.graph.downloadUrl": "https://download.example/sibling"}));
    push_partial(&fake, b"readable");
    assert_eq!(
        api.read_file("sibling", 0, 32).await.expect("sibling"),
        b"readable"
    );
}

#[wasm_bindgen_test]
async fn multiple_browser_mounts_share_authorization_and_its_writer() {
    let fake = FakeOAuthRuntime::new(1_700_000_000);
    let api = fake_api(&fake, None);
    sign_in(&api, &fake, "shared-access").await;
    api.set_save_callback(Function::new_no_args("return Promise.resolve()"))
        .expect("register writer");
    let driver = crate::drivers::browser::BrowserDriverApi::new();
    driver
        .mount_onedrive("first".into(), "first".into(), &api)
        .expect("first mount");
    driver
        .mount_onedrive("second".into(), "second".into(), &api)
        .expect("second mount");
    driver
        .disconnect_workspace("first".into())
        .await
        .expect("disconnect one");
    fake.push_json(
        200,
        json!({
            "@microsoft.graph.downloadUrl": "https://download.example/note"
        }),
    );
    push_partial(&fake, b"shared");
    assert_eq!(
        driver
            .read_text("second".into(), "note".into())
            .await
            .expect("other mount still reads"),
        "shared"
    );
    assert!(api.pending_update().expect("pending update").is_none());
    assert!(
        fake.requests()[1]
            .headers
            .iter()
            .any(|(name, value)| name == "authorization"
                && value == "Bearer shared-access")
    );
}

#[wasm_bindgen_test]
async fn reconnected_browser_mount_saves_rotation_after_read_is_dropped() {
    let fake = FakeOAuthRuntime::new(1_700_000_000);
    let api = fake_api(&fake, None);
    sign_in(&api, &fake, "first-access").await;
    api.save_pending(Function::new_no_args("return Promise.resolve()"))
        .await
        .expect("persist initial grant before mounting");

    let (saved, snapshot) = oneshot::channel();
    let mut saved = Some(saved);
    let writer =
        Closure::<dyn FnMut(String) -> JsValue>::new(move |encoded: String| {
            saved
                .take()
                .expect("one rotated snapshot")
                .send(parse_json(&encoded))
                .expect("report save");
            Promise::resolve(&JsValue::UNDEFINED).into()
        });
    api.set_save_callback(writer.as_ref().unchecked_ref::<Function>().clone())
        .expect("register writer");
    let driver = crate::drivers::browser::BrowserDriverApi::new();
    driver
        .mount_onedrive("drive".into(), "drive".into(), &api)
        .expect("mount");
    driver
        .disconnect_workspace("drive".into())
        .await
        .expect("disconnect");
    assert!(
        driver
            .connect_workspace("drive".into(), false)
            .await
            .expect("reconnect")
    );
    fake.push_json(401, json!({}));
    let refresh = fake.defer_response();
    let mut read = Box::pin(driver.read_text("drive".into(), "note".into()));
    assert!(futures::poll!(read.as_mut()).is_pending());
    drop(read);
    refresh
        .send(refresh_response("rotated-access"))
        .expect("complete detached renewal");

    let update = observed_save(snapshot).await;
    assert_eq!(update["identity"], "saved-record");
    assert_eq!(field(&update, &["access_token"]), "rotated-access");
    assert_eq!(field(&update, &["refresh_token"]), "rotated-refresh");
    api.flush_pending().await.expect("finish durable write");
    assert!(api.pending_update().expect("snapshot").is_none());
}

#[wasm_bindgen_test]
async fn registered_writer_retries_the_unacknowledged_generation() {
    let fake = FakeOAuthRuntime::new(1_700_000_000);
    let api = fake_api(&fake, None);
    sign_in(&api, &fake, "pending-access").await;
    let (first, failed) = oneshot::channel();
    let (second, retried) = oneshot::channel();
    let mut first = Some(first);
    let mut second = Some(second);
    let mut resolve = None;
    let deferred = Promise::new(&mut |resolver, _| resolve = Some(resolver));
    let writer =
        Closure::<dyn FnMut(String) -> JsValue>::new(move |encoded: String| {
            if let Some(first) = first.take() {
                first.send(parse_json(&encoded)).expect("failed snapshot");
                Promise::reject(&JsValue::from_str("secret-writer-error"))
                    .into()
            } else {
                second
                    .take()
                    .expect("one retry")
                    .send(parse_json(&encoded))
                    .expect("retried snapshot");
                deferred.clone().into()
            }
        });
    api.set_save_callback(writer.as_ref().unchecked_ref::<Function>().clone())
        .expect("register writer");
    assert_eq!(
        error_name(
            api.set_save_callback(Function::new_no_args(
                "return Promise.resolve()"
            ))
            .expect_err("cannot replace registered writer")
        ),
        "HostSaveError",
    );
    let driver = crate::drivers::browser::BrowserDriverApi::new();
    driver
        .mount_onedrive("drive".into(), "drive".into(), &api)
        .expect("mount");
    let failed = observed_save(failed).await;
    let retried = observed_save(retried).await;
    assert_eq!(
        parse_json(&api.save_status().expect("status")),
        json!({"state": "failed", "generation": failed["generation"]}),
    );
    assert_eq!(retried, failed);
    assert_eq!(field(&retried, &["access_token"]), "pending-access");
    resolve
        .expect("resolver")
        .call0(&JsValue::UNDEFINED)
        .expect("commit retry");
    api.flush_pending().await.expect("wait for durable retry");
    assert!(api.pending_update().expect("snapshot").is_none());
    assert_eq!(
        error_name(
            api.save_pending(Function::new_no_args("return Promise.resolve()"))
                .await
                .expect_err("manual save cannot change the writer")
        ),
        "HostSaveError",
    );
}

#[wasm_bindgen_test]
async fn browser_unmount_drains_reads_before_settling_renewal_and_flushing() {
    let fake = FakeOAuthRuntime::new(1_700_000_000);
    let api = fake_api(&fake, None);
    sign_in(&api, &fake, "first-access").await;
    api.save_pending(Function::new_no_args("return Promise.resolve()"))
        .await
        .expect("persist initial grant before mounting");

    let writable = Rc::new(Cell::new(false));
    let allow_write = writable.clone();
    let writer =
        Closure::<dyn FnMut(String) -> JsValue>::new(move |encoded: String| {
            let update = parse_json(&encoded);
            assert_eq!(field(&update, &["access_token"]), "rotated-access");
            if allow_write.get() {
                Promise::resolve(&JsValue::UNDEFINED).into()
            } else {
                Promise::reject(&JsValue::from_str("temporary write failure"))
                    .into()
            }
        });
    api.set_save_callback(writer.as_ref().unchecked_ref::<Function>().clone())
        .expect("register writer");
    let driver = crate::drivers::browser::BrowserDriverApi::new();
    driver
        .mount_onedrive("drive".into(), "drive".into(), &api)
        .expect("mount");
    let metadata = fake.defer_response();
    let refresh = fake.defer_response();
    let mut read = Box::pin(driver.read_text("drive".into(), "note".into()));
    assert!(futures::poll!(read.as_mut()).is_pending());
    let unmount = driver.unmount_workspace("drive".into());
    futures::pin_mut!(unmount);
    assert!(futures::poll!(unmount.as_mut()).is_pending());
    TimeoutFuture::new(0).await;
    assert!(futures::poll!(unmount.as_mut()).is_pending());
    assert!(driver.is_connected("drive".into()).is_err());

    metadata
        .send(
            oauth2::http::Response::builder()
                .status(401)
                .body(Vec::new())
                .expect("unauthorized response"),
        )
        .expect("reject access token");
    assert!(futures::poll!(read.as_mut()).is_pending());
    drop(read);
    assert!(futures::poll!(unmount.as_mut()).is_pending());
    refresh
        .send(refresh_response("rotated-access"))
        .expect("complete detached renewal");

    assert_eq!(
        error_name(unmount.await.expect_err("report failed shutdown write")),
        "HostSaveError",
    );
    assert!(api.pending_update().expect("snapshot").is_some());
    writable.set(true);
    api.flush_pending().await.expect("retry from original host");
    assert!(api.pending_update().expect("snapshot").is_none());
}

#[wasm_bindgen_test]
async fn expired_redirect_continuations_cannot_be_restored() {
    let fake = FakeOAuthRuntime::new(1_700_000_000);
    let api = fake_api(&fake, None);
    let redirect = parse_json(
        &api.begin_redirect("https://host.example/callback")
            .await
            .expect("begin"),
    );
    let expiry = redirect["expires_at"].as_u64().expect("expiry");
    fake.advance(expiry - 1_700_000_000 + 1);
    let restored = fake_api(&fake, None);
    let error = restored
        .resume_redirect()
        .expect_err("expired continuation");
    assert_eq!(error_name(error), "ExpiredError");
    assert!(fake.requests().is_empty());
}

#[wasm_bindgen_test]
async fn dropping_a_save_waiter_does_not_release_the_serialized_host_write() {
    let fake = FakeOAuthRuntime::new(1_700_000_000);
    let api = fake_api(&fake, None);
    sign_in(&api, &fake, "first-token").await;
    let resolver = Rc::new(RefCell::new(None::<Function>));
    let resolver_slot = resolver.clone();
    let deferred = Promise::new(&mut move |resolve, _reject| {
        *resolver_slot.borrow_mut() = Some(resolve);
    });
    let snapshots = Rc::new(RefCell::new(Vec::new()));
    let captured = snapshots.clone();
    let callback =
        Closure::<dyn FnMut(String) -> JsValue>::new(move |encoded: String| {
            let mut snapshots = captured.borrow_mut();
            snapshots.push(parse_json(&encoded));
            if snapshots.len() == 1 {
                deferred.clone().into()
            } else {
                Promise::resolve(&JsValue::UNDEFINED).into()
            }
        });
    let mut save = Box::pin(
        api.save_pending(callback.as_ref().unchecked_ref::<Function>().clone()),
    );
    assert!(futures::poll!(save.as_mut()).is_pending());
    drop(save);
    JsFuture::from(Promise::resolve(&JsValue::UNDEFINED))
        .await
        .expect("start detached save");
    assert_eq!(snapshots.borrow().len(), 1);
    renew(&api, &fake, "newer-token").await;
    let overtaking_calls = Rc::new(Cell::new(0));
    let calls = overtaking_calls.clone();
    let later_callback =
        Closure::<dyn FnMut(String) -> JsValue>::new(move |_| {
            calls.set(calls.get() + 1);
            Promise::resolve(&JsValue::UNDEFINED).into()
        });
    let later_save = api.save_pending(
        later_callback.as_ref().unchecked_ref::<Function>().clone(),
    );
    futures::pin_mut!(later_save);
    assert!(futures::poll!(later_save.as_mut()).is_pending());
    JsFuture::from(Promise::resolve(&JsValue::UNDEFINED))
        .await
        .expect("queue later save");
    assert_eq!(overtaking_calls.get(), 0);
    resolver
        .borrow()
        .as_ref()
        .expect("resolver")
        .call0(&JsValue::UNDEFINED)
        .expect("resolve first write");
    later_save.await.expect("serialized save completes");
    assert_eq!(snapshots.borrow().len(), 2);
    assert_eq!(
        field(&snapshots.borrow()[1], &["access_token"]),
        "newer-token"
    );
    assert_eq!(overtaking_calls.get(), 0);
    assert_eq!(
        parse_json(&api.save_status().expect("status"))["state"],
        "saved"
    );
}

#[wasm_bindgen_test]
async fn device_host_surface_preserves_provider_instructions_and_activates_credentials()
 {
    let fake = FakeOAuthRuntime::new(1_700_000_000);
    let api = fake_api(&fake, None);
    let response = json!({
        "device_code": "private-device-sentinel",
        "user_code": "DISPLAY-CODE",
        "verification_uri": "https://microsoft.com/devicelogin",
        "expires_in": 900,
        "interval": 5,
    });
    fake.push_json(200, response.clone());
    let old = parse_json(&api.begin_device().await.expect("old attempt"));
    fake.push_json(200, response);
    let instructions =
        parse_json(&api.begin_device().await.expect("device instructions"));
    assert_eq!(
        instructions["verification_uri"],
        "https://microsoft.com/devicelogin"
    );
    assert_eq!(instructions["user_code"], "DISPLAY-CODE");
    assert!(instructions["verification_uri_complete"].is_null());
    assert!(instructions.get("device_code").is_none());
    assert_eq!(
        error_name(
            api.poll_device(attempt(&old))
                .await
                .expect_err("stale handle")
        ),
        "CancelledError"
    );
    api.cancel(attempt(&old))
        .expect("ignore stale device handle");
    assert_eq!(fake.requests().len(), 2);
    fake.push_json(
        200,
        json!({
            "access_token": "device-access-token",
            "token_type": "Bearer",
            "expires_in": 3600,
        }),
    );
    api.poll_device(attempt(&instructions))
        .await
        .expect("device authorization");
    api.connect().expect("connect authorized device grant");
    let pending =
        parse_json(&api.pending_update().expect("snapshot").expect("pending"));
    assert_eq!(field(&pending, &["access_token"]), "device-access-token");
    assert!(
        credential_field(&pending, &["refresh_token"])
            .get("value")
            .is_none()
    );

    let save = Function::new_with_args("raw", "
        const saved = {type: 'onedrive', root: 'keep-root', refresh_token: 'old',
                       binding: {future: 'keep-extension'}};
        const {storage_type, fields} = JSON.parse(raw);
        if (storage_type !== saved.type) throw new Error('provider mismatch');
        for (const {path, value} of fields) {
            let target = saved;
            for (const key of path.slice(0, -1)) {
                target = target[key] ??= {};
            }
            const key = path.at(-1);
            if (value === undefined) delete target[key];
            else target[key] = value;
        }
        if (saved.access_token !== 'device-access-token' ||
            'refresh_token' in saved ||
            saved.root !== 'keep-root' ||
            saved.binding.future !== 'keep-extension' ||
            saved.binding.provider !== 'onedrive') {
            throw new Error('incorrect persisted fields');
        }
    ");
    api.save_pending(save)
        .await
        .expect("save provider-owned fields");
}

#[wasm_bindgen_test]
fn browser_update_distinguishes_null_from_removal() {
    let update = CredentialUpdate {
        generation: 1,
        storage_type: "onedrive",
        fields: vec![
            crate::domain::CredentialEdit {
                path: &["access_token"],
                value: Some(Value::Null),
            },
            crate::domain::CredentialEdit {
                path: &["refresh_token"],
                value: None,
            },
        ],
    };
    let encoded = parse_json(
        &update_json("saved-record", &update)
            .ok()
            .expect("encode update"),
    );
    assert_eq!(
        credential_field(&encoded, &["access_token"]).get("value"),
        Some(&Value::Null)
    );
    assert!(
        credential_field(&encoded, &["refresh_token"])
            .get("value")
            .is_none()
    );
}

#[wasm_bindgen_test]
async fn stale_callback_preserves_the_current_persisted_attempt() {
    let fake = FakeOAuthRuntime::new(1_700_000_000);
    let api = fake_api(&fake, None);
    let old = parse_json(
        &api.begin_redirect("https://host.example/callback")
            .await
            .expect("old attempt"),
    );
    let current = parse_json(
        &api.begin_redirect("https://host.example/callback")
            .await
            .expect("current attempt"),
    );
    assert_eq!(
        error_name(
            api.begin_redirect("https://host.example/callback?bad=1")
                .await
                .expect_err("invalid replacement")
        ),
        "SetupError"
    );
    assert_eq!(
        error_name(
            api.complete_redirect(&callback(&old))
                .await
                .expect_err("stale callback")
        ),
        "InvalidCallbackError"
    );
    api.cancel(attempt(&old))
        .expect("ignore stale same-owner handle");
    drop(api);
    let restored = fake_api(&fake, None);
    restored
        .resume_redirect()
        .expect("current record was not deleted");
    restored
        .cancel(attempt(&current))
        .expect("ignore handle from the previous host");
    fake.push_json(
        200,
        json!({
            "access_token": "current-grant", "token_type": "Bearer"
        }),
    );
    restored
        .complete_redirect(&callback(&current))
        .await
        .expect("current callback");
    assert_eq!(fake.requests().len(), 1);
    let reloaded = fake_api(&fake, None);
    assert!(
        reloaded.resume_redirect().is_err(),
        "consumption survives page reload"
    );
}

#[wasm_bindgen_test]
async fn redirect_does_not_exchange_if_continuation_removal_fails() {
    let fake = FakeOAuthRuntime::new(1_700_000_000);
    let mut api = fake_api(&fake, None);
    let redirect = parse_json(
        &api.begin_redirect("https://host.example/callback")
            .await
            .expect("redirect"),
    );
    let broken = Function::new_with_args(
        "storage",
        "return {getItem: key => storage.getItem(key), removeItem: () => { throw new Error('denied'); }}",
    )
    .call1(&JsValue::UNDEFINED, &api.temporary_storage)
    .expect("install failing storage for this handle");
    let storage = std::mem::replace(&mut api.temporary_storage, broken);
    let result = api.complete_redirect(&callback(&redirect)).await;
    api.temporary_storage = storage;
    assert_eq!(
        error_name(result.expect_err("cannot remove continuation")),
        "ContinuationStorageError"
    );
    assert!(fake.requests().is_empty());
    assert!(api.load_continuation().expect("storage").is_some());
    api.cancel(attempt(&redirect)).expect("remove continuation");
}

#[wasm_bindgen_test]
async fn redirect_requires_same_http_origin() {
    let fake = FakeOAuthRuntime::new(1_700_000_000);
    let api = fake_api(&fake, None);
    for uri in [
        "https://other.example/callback",
        "http://host.example/callback",
        "anymount://host.example/callback",
    ] {
        assert_eq!(
            error_name(
                api.begin_redirect(uri).await.expect_err("wrong origin")
            ),
            "SetupError"
        );
    }
    let location =
        js_sys::Reflect::get(&js_sys::global(), &JsValue::from_str("location"))
            .expect("location");
    let previous = js_sys::Reflect::get(&location, &JsValue::from_str("href"))
        .expect("href");
    js_sys::Reflect::set(
        &location,
        &JsValue::from_str("href"),
        &JsValue::from_str("http://host.example/"),
    )
    .expect("http location");
    let redirect = api
        .begin_redirect("http://host.example/callback")
        .await
        .expect("same HTTP origin");
    api.cancel(attempt(&parse_json(&redirect))).expect("cancel");
    js_sys::Reflect::set(&location, &JsValue::from_str("href"), &previous)
        .expect("restore location");
}

#[wasm_bindgen_test]
async fn stale_owner_cannot_consume_cancel_or_replace_newer_attempt() {
    let fake = FakeOAuthRuntime::new(1_700_000_000);
    let old = fake_api(&fake, None);
    let old_redirect = parse_json(
        &old.begin_redirect("https://host.example/callback")
            .await
            .expect("old"),
    );
    let current = fake_api(&fake, None);
    let redirect = parse_json(
        &current
            .begin_redirect("https://host.example/callback")
            .await
            .expect("new"),
    );
    assert_eq!(
        error_name(
            old.complete_redirect(&callback(&old_redirect))
                .await
                .expect_err("stale completion")
        ),
        "InvalidCallbackError"
    );
    assert_eq!(
        error_name(
            old.begin_redirect("https://host.example/callback")
                .await
                .expect_err("stale replacement")
        ),
        "CancelledError"
    );
    old.cancel(attempt(&old_redirect))
        .expect("stale cancellation");
    assert_eq!(
        error_name(old.resume_redirect().expect_err("stale resume")),
        "InvalidCallbackError"
    );
    old.cancel(attempt(&old_redirect))
        .expect("cancellation after failed resume");
    let restored = fake_api(&fake, None);
    restored.resume_redirect().expect("new attempt remains");
    fake.push_json(
        200,
        json!({"access_token": "current", "token_type": "Bearer"}),
    );
    restored
        .complete_redirect(&callback(&redirect))
        .await
        .expect("current completion");
    assert_eq!(fake.requests().len(), 1);
}

#[wasm_bindgen_test]
async fn failed_device_begin_supersedes_stored_redirect() {
    let fake = FakeOAuthRuntime::new(1_700_000_000);
    let api = fake_api(&fake, None);
    let redirect = parse_json(
        &api.begin_redirect("https://host.example/callback")
            .await
            .expect("redirect"),
    );
    drop(api);
    let api = fake_api(&fake, None);
    fake.push_error(AuthorizationError::Temporary);
    assert_eq!(
        error_name(api.begin_device().await.expect_err("device failure")),
        "TemporaryError"
    );
    assert!(fake_api(&fake, None).resume_redirect().is_err());
    assert!(api.complete_redirect(&callback(&redirect)).await.is_err());
    assert_eq!(fake.requests().len(), 1);
}

#[wasm_bindgen_test]
async fn pending_device_begin_cannot_outlive_a_new_redirect() {
    let fake = FakeOAuthRuntime::new(1_700_000_000);
    let old = fake_api(&fake, None);
    let response = fake.defer_response();
    let begin = old.begin_device();
    futures::pin_mut!(begin);
    assert!(futures::poll!(begin.as_mut()).is_pending());
    let marker = old
        .load_continuation()
        .expect("storage")
        .expect("device marker");
    assert!(marker.starts_with("device:"));
    assert!(!marker.contains("private-device"));

    let current = fake_api(&fake, None);
    let redirect = parse_json(
        &current
            .begin_redirect("https://host.example/callback")
            .await
            .expect("new redirect"),
    );
    response
        .send(
            oauth2::http::Response::builder()
                .status(200)
                .header("content-type", "application/json")
                .body(
                    serde_json::to_vec(&json!({
                        "device_code": "private-device", "user_code": "SHOW",
                        "verification_uri": "https://microsoft.com/devicelogin",
                        "expires_in": 900, "interval": 5
                    }))
                    .expect("response"),
                )
                .expect("HTTP response"),
        )
        .expect("deliver instructions");
    assert_eq!(
        error_name(begin.await.expect_err("superseded device")),
        "CancelledError"
    );
    old.cancel(attempt(&redirect))
        .expect("ignore another owner's handle");
    let restored = fake_api(&fake, None);
    restored.resume_redirect().expect("new redirect remains");
    fake.push_json(
        200,
        json!({"access_token": "current", "token_type": "Bearer"}),
    );
    restored
        .complete_redirect(&callback(&redirect))
        .await
        .expect("complete new redirect");
}

#[wasm_bindgen_test]
async fn superseded_device_poll_sends_no_token_request_after_initial_delay() {
    let fake = FakeOAuthRuntime::new(1_700_000_000);
    let old = fake_api(&fake, None);
    fake.push_json(
        200,
        json!({
            "device_code": "private-device", "user_code": "SHOW",
            "verification_uri": "https://microsoft.com/devicelogin",
            "expires_in": 900, "interval": 5
        }),
    );
    let instructions =
        parse_json(&old.begin_device().await.expect("device instructions"));
    let poll = old.poll_device(attempt(&instructions));
    futures::pin_mut!(poll);
    assert!(futures::poll!(poll.as_mut()).is_pending());
    assert_eq!(fake.sleeps(), vec![std::time::Duration::from_secs(5)]);
    let current = fake_api(&fake, None);
    let redirect = current
        .begin_redirect("https://host.example/callback")
        .await
        .expect("new redirect");
    assert_eq!(
        error_name(poll.await.expect_err("superseded poll")),
        "CancelledError"
    );
    assert_eq!(fake.requests().len(), 1);
    current
        .cancel(attempt(&parse_json(&redirect)))
        .expect("cancel redirect");
}

#[wasm_bindgen_test]
async fn superseded_device_poll_sends_no_retry() {
    for error in ["authorization_pending", "slow_down"] {
        let fake = FakeOAuthRuntime::new(1_700_000_000);
        let old = fake_api(&fake, None);
        fake.push_json(
            200,
            json!({
                "device_code": "private-device", "user_code": "SHOW",
                "verification_uri": "https://microsoft.com/devicelogin",
                "expires_in": 900, "interval": 5
            }),
        );
        let instructions =
            parse_json(&old.begin_device().await.expect("device instructions"));
        fake.push_json(400, json!({"error": error}));
        let poll = old.poll_device(attempt(&instructions));
        futures::pin_mut!(poll);
        assert!(futures::poll!(poll.as_mut()).is_pending());
        gloo_timers::future::TimeoutFuture::new(0).await;
        assert!(futures::poll!(poll.as_mut()).is_pending());
        assert_eq!(fake.requests().len(), 2);
        assert_eq!(fake.sleeps().len(), 2);
        let current = fake_api(&fake, None);
        let redirect = current
            .begin_redirect("https://host.example/callback")
            .await
            .expect("new redirect");
        assert_eq!(
            error_name(poll.await.expect_err("superseded poll")),
            "CancelledError"
        );
        assert_eq!(fake.requests().len(), 2);
        current
            .cancel(attempt(&parse_json(&redirect)))
            .expect("cancel redirect");
    }
}

#[wasm_bindgen_test]
async fn pending_device_poll_cannot_install_after_a_new_redirect() {
    let fake = FakeOAuthRuntime::new(1_700_000_000);
    let old = fake_api(&fake, None);
    fake.push_json(
        200,
        json!({
            "device_code": "private-device", "user_code": "SHOW",
            "verification_uri": "https://microsoft.com/devicelogin",
            "expires_in": 900, "interval": 5
        }),
    );
    let instructions =
        parse_json(&old.begin_device().await.expect("device instructions"));
    let response = fake.defer_response();
    let poll = old.poll_device(attempt(&instructions));
    futures::pin_mut!(poll);
    assert!(futures::poll!(poll.as_mut()).is_pending());
    gloo_timers::future::TimeoutFuture::new(0).await;
    assert!(futures::poll!(poll.as_mut()).is_pending());
    assert_eq!(fake.requests().len(), 2);

    let current = fake_api(&fake, None);
    let redirect = parse_json(
        &current
            .begin_redirect("https://host.example/callback")
            .await
            .expect("new redirect"),
    );
    response
        .send(
            oauth2::http::Response::builder()
                .status(200)
                .header("content-type", "application/json")
                .body(
                    serde_json::to_vec(&json!({
                        "access_token": "obsolete-grant", "token_type": "Bearer"
                    }))
                    .expect("response"),
                )
                .expect("HTTP response"),
        )
        .expect("deliver grant");
    assert_eq!(
        error_name(poll.await.expect_err("superseded poll")),
        "CancelledError"
    );
    assert!(old.pending_update().expect("snapshot").is_none());
    assert!(old.connect().is_err());
    old.cancel(attempt(&instructions))
        .expect("cancel stale device");
    let restored = fake_api(&fake, None);
    restored.resume_redirect().expect("new redirect remains");
    fake.push_json(
        200,
        json!({"access_token": "current", "token_type": "Bearer"}),
    );
    restored
        .complete_redirect(&callback(&redirect))
        .await
        .expect("complete new redirect");
}

#[wasm_bindgen_test]
async fn newer_device_attempt_survives_pending_begin_on_same_owner() {
    let fake = FakeOAuthRuntime::new(1_700_000_000);
    let api = fake_api(&fake, None);
    let response = fake.defer_response();
    let old = api.begin_device();
    futures::pin_mut!(old);
    assert!(futures::poll!(old.as_mut()).is_pending());
    let old_marker = api
        .load_continuation()
        .expect("storage")
        .expect("old marker");
    let instructions = json!({
        "device_code": "private-device", "user_code": "SHOW",
        "verification_uri": "https://microsoft.com/devicelogin",
        "expires_in": 900, "interval": 5
    });
    fake.push_json(200, instructions.clone());
    let current = parse_json(&api.begin_device().await.expect("new device"));
    let new_marker = api
        .load_continuation()
        .expect("storage")
        .expect("new marker");
    assert_ne!(old_marker, new_marker);
    response
        .send(
            oauth2::http::Response::builder()
                .status(200)
                .header("content-type", "application/json")
                .body(serde_json::to_vec(&instructions).expect("response"))
                .expect("HTTP response"),
        )
        .expect("deliver old instructions");
    assert_eq!(
        error_name(old.await.expect_err("superseded device")),
        "CancelledError"
    );
    assert_eq!(api.load_continuation().expect("storage"), Some(new_marker));
    fake.push_json(
        200,
        json!({"access_token": "current-device", "token_type": "Bearer"}),
    );
    api.poll_device(attempt(&current))
        .await
        .expect("complete new device");
    assert_eq!(
        field(
            &parse_json(
                &api.pending_update().expect("snapshot").expect("pending")
            ),
            &["access_token"],
        ),
        "current-device"
    );
}

#[wasm_bindgen_test]
async fn failed_device_poll_releases_its_owned_slot() {
    let fake = FakeOAuthRuntime::new(1_700_000_000);
    let api = fake_api(&fake, None);
    fake.push_json(
        200,
        json!({
            "device_code": "private-device", "user_code": "SHOW",
            "verification_uri": "https://microsoft.com/devicelogin",
            "expires_in": 900, "interval": 5
        }),
    );
    let instructions =
        parse_json(&api.begin_device().await.expect("device instructions"));
    fake.push_json(400, json!({"error": "access_denied"}));
    assert_eq!(
        error_name(
            api.poll_device(attempt(&instructions))
                .await
                .expect_err("declined")
        ),
        "DeclinedError"
    );
    assert!(api.load_continuation().expect("storage").is_none());
    let redirect = api
        .begin_redirect("https://host.example/callback")
        .await
        .expect("redirect after failed poll");
    api.cancel(attempt(&parse_json(&redirect)))
        .expect("cancel redirect");
}

#[wasm_bindgen_test]
async fn fresh_owner_can_cancel_or_switch_the_observed_redirect() {
    let fake = FakeOAuthRuntime::new(1_700_000_000);
    let api = fake_api(&fake, None);
    api.begin_redirect("https://host.example/callback")
        .await
        .expect("redirect");
    drop(api);
    let api = fake_api(&fake, None);
    let resumed = api.resume_redirect().expect("resume stored attempt");
    api.cancel(&resumed).expect("cancel stored attempt");
    assert!(fake_api(&fake, None).resume_redirect().is_err());
    api.begin_redirect("https://host.example/callback")
        .await
        .expect("another redirect");
    drop(api);
    let api = fake_api(&fake, None);
    fake.push_json(
        200,
        json!({
            "device_code": "private",
            "user_code": "SHOW-CODE",
            "verification_uri": "https://microsoft.com/devicelogin",
            "expires_in": 900,
            "interval": 5,
        }),
    );
    let instructions =
        parse_json(&api.begin_device().await.expect("switch to device"));
    assert!(fake_api(&fake, None).resume_redirect().is_err());
    api.cancel(attempt(&instructions)).expect("cancel device");
}

#[wasm_bindgen_test]
async fn failed_history_cleanup_preserves_attempt_until_successful_navigation()
{
    let fake = FakeOAuthRuntime::new(1_700_000_000);
    let api = fake_api(&fake, None);
    let redirect = parse_json(
        &api.begin_redirect("https://host.example/callback")
            .await
            .expect("redirect"),
    );
    let callback_url = callback(&redirect);
    let global = js_sys::global();
    let location =
        js_sys::Reflect::get(&global, &JsValue::from_str("location"))
            .expect("location");
    let history = js_sys::Reflect::get(&global, &JsValue::from_str("history"))
        .expect("history");
    let original_href = JsValue::from_str("https://host.example/");
    let original_replace =
        js_sys::Reflect::get(&history, &JsValue::from_str("replaceState"))
            .expect("replaceState");
    js_sys::Reflect::set(&location, &JsValue::from_str("href"), &original_href)
        .expect("other location");
    assert_eq!(
        error_name(
            api.complete_redirect(&callback_url)
                .await
                .expect_err("wrong location")
        ),
        "InvalidCallbackError"
    );
    assert!(api.load_continuation().expect("storage").is_some());
    js_sys::Reflect::set(
        &location,
        &JsValue::from_str("href"),
        &JsValue::from_str(&callback_url),
    )
    .expect("callback location");
    js_sys::Reflect::set(
        &history,
        &JsValue::from_str("replaceState"),
        &Function::new_no_args("throw new Error('denied')"),
    )
    .expect("failing history");
    assert_eq!(
        error_name(
            api.complete_redirect(&callback_url)
                .await
                .expect_err("cleanup failed")
        ),
        "SetupError"
    );
    assert!(fake.requests().is_empty());
    assert!(api.load_continuation().expect("storage").is_some());
    js_sys::Reflect::set(
        &history,
        &JsValue::from_str("replaceState"),
        &original_replace,
    )
    .expect("restore history");
    fake.push_json(
        200,
        json!({"access_token": "token", "token_type": "Bearer"}),
    );
    api.complete_redirect(&callback_url)
        .await
        .expect("clean and exchange");
    assert_eq!(
        js_sys::Reflect::get(&location, &JsValue::from_str("href"))
            .expect("clean href")
            .as_string()
            .as_deref(),
        Some("https://host.example/callback")
    );
    assert!(api.load_continuation().expect("storage").is_none());
    js_sys::Reflect::set(&location, &JsValue::from_str("href"), &original_href)
        .expect("restore location");
}

#[wasm_bindgen_test]
async fn redirect_waits_for_renewal_and_requires_its_saved_generation() {
    let fake = FakeOAuthRuntime::new(1_700_000_000);
    let api = fake_api(&fake, None);
    sign_in(&api, &fake, "first").await;
    api.save_pending(Function::new_no_args("return Promise.resolve()"))
        .await
        .expect("save initial grant");
    let response = fake.defer_response();
    let generation = api.connector.status().generation;
    let renewal = api.connector.request_credentials(Some(generation));
    futures::pin_mut!(renewal);
    assert!(futures::poll!(renewal.as_mut()).is_pending());
    JsFuture::from(Promise::resolve(&JsValue::UNDEFINED))
        .await
        .expect("start renewal");
    let redirect = api.begin_redirect("https://host.example/callback");
    futures::pin_mut!(redirect);
    assert!(futures::poll!(redirect.as_mut()).is_pending());
    let newer = api.begin_redirect("https://host.example/callback");
    futures::pin_mut!(newer);
    assert!(futures::poll!(newer.as_mut()).is_pending());
    response.send(oauth2::http::Response::builder().status(200)
        .header("content-type", "application/json")
        .body(serde_json::to_vec(&json!({"access_token":"rotated", "refresh_token":"rotated-refresh", "token_type":"Bearer", "expires_in":3600})).expect("response"))
        .expect("HTTP response")).expect("deliver renewal");
    renewal.await.expect("renewed");
    assert_eq!(
        error_name(redirect.await.expect_err("superseded redirect")),
        "CancelledError"
    );
    assert_eq!(
        error_name(newer.await.expect_err("unsaved renewal")),
        "HostSaveError"
    );
    assert!(api.load_continuation().expect("storage").is_none());
    api.save_pending(Function::new_no_args("return Promise.resolve()"))
        .await
        .expect("save renewal");
    let redirect = api
        .begin_redirect("https://host.example/callback")
        .await
        .expect("durable redirect");
    api.cancel(attempt(&parse_json(&redirect))).expect("cancel");
}

#[wasm_bindgen_test]
async fn failed_older_save_keeps_newer_generation_pending() {
    let fake = FakeOAuthRuntime::new(1_700_000_000);
    let api = fake_api(&fake, None);
    sign_in(&api, &fake, "first").await;
    let reject = Rc::new(RefCell::new(None::<Function>));
    let slot = reject.clone();
    let deferred = Promise::new(&mut move |_resolve, reject| {
        *slot.borrow_mut() = Some(reject);
    });
    let callback = Closure::<dyn FnMut(String) -> JsValue>::new(move |_| {
        deferred.clone().into()
    });
    let save =
        api.save_pending(callback.as_ref().unchecked_ref::<Function>().clone());
    futures::pin_mut!(save);
    assert!(futures::poll!(save.as_mut()).is_pending());
    JsFuture::from(Promise::resolve(&JsValue::UNDEFINED))
        .await
        .expect("start save");
    renew(&api, &fake, "newer").await;
    let newest = api.connector.status().generation;
    reject
        .borrow()
        .as_ref()
        .expect("reject")
        .call0(&JsValue::UNDEFINED)
        .expect("reject save");
    assert_eq!(
        error_name(save.await.expect_err("old save failed")),
        "HostSaveError"
    );
    assert_eq!(
        parse_json(&api.save_status().expect("status")),
        json!({"state":"pending", "generation":newest})
    );
    api.save_pending(Function::new_no_args("return Promise.resolve()"))
        .await
        .expect("save latest");
    assert_eq!(
        parse_json(&api.save_status().expect("status")),
        json!({"state":"saved", "generation":newest})
    );
}

use super::JsStorageConnector;
use js_sys::{Array, Function, Reflect};
use serde_json::{Value, json};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_test::wasm_bindgen_test;

const REDIRECT: &str = "https://host.example/callback";

fn install_browser_globals() -> (Function, Array, Array) {
    let fixture: Array = Function::new_no_args(
        r#"
        const names = [
            'Window', 'location', 'history', 'sessionStorage', 'fetch', 'showDirectoryPicker'
        ];
        const saved = names.map(name => Object.getOwnPropertyDescriptor(globalThis, name));
        const entries = new Map();
        const requests = [];
        const picks = [];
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
            showDirectoryPicker: { configurable: true, value: async () => {
                picks.push(true);
                return { async *values() { yield { name: 'folder', kind: 'directory' }; } };
            } }
        });
        const restore = () => names.forEach((name, i) => {
            if (saved[i]) Object.defineProperty(globalThis, name, saved[i]);
            else delete globalThis[name];
        });
        return [restore, requests, picks];
        "#,
    )
    .call0(&JsValue::UNDEFINED)
    .expect("install browser globals")
    .unchecked_into();
    (
        fixture.get(0).unchecked_into(),
        fixture.get(1).unchecked_into(),
        fixture.get(2).unchecked_into(),
    )
}

fn global(name: &str) -> JsValue {
    Reflect::get(&js_sys::global(), &name.into()).expect("browser global")
}

fn callback(authorization_url: &str) -> String {
    let url = url::Url::parse(authorization_url).expect("authorization URL");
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
    let (restore, requests, picks) = install_browser_globals();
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
        error_name(page.open().await.expect_err("sign-in required")),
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

    let failed = page.begin_redirect(REDIRECT).await.expect("begin redirect");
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

    let stale = page.begin_redirect(REDIRECT).await.expect("first redirect");
    let current = page
        .begin_redirect(REDIRECT)
        .await
        .expect("second redirect");
    drop(page);

    let page = api();
    navigate_to_callback(&callback(&stale));
    assert_eq!(
        error_name(page.complete_redirect().await.expect_err("stale callback")),
        "InvalidCallbackError"
    );
    assert_eq!(requests.length(), 0);

    let current_callback = callback(&current);
    navigate_to_callback(&current_callback);
    let storage = page.complete_redirect().await.expect("matching callback");
    assert!(page.begin_redirect(REDIRECT).await.is_err());
    drop(page);
    navigate_to_callback(&current_callback);
    assert!(api().complete_redirect().await.is_err());
    assert_eq!(requests.length(), 1);

    let listing: Value =
        serde_json::from_str(&storage.read_dir("").await.expect("list root"))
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

    let local =
        JsStorageConnector::new(r#"{"type":"browser"}"#, "local".into())
            .expect("browser storage config");
    assert_eq!(
        error_name(
            local
                .begin_redirect(REDIRECT)
                .await
                .expect_err("no redirect")
        ),
        "NotSupportedError"
    );
    assert_eq!(
        error_name(local.complete_redirect().await.expect_err("no redirect")),
        "NotSupportedError"
    );
    assert_eq!(picks.length(), 0);
    let storage = local.open().await.expect("open local storage");
    drop(local);
    let (first, second) =
        futures::join!(storage.read_dir(""), storage.read_dir(""));
    let expected = json!([{"name": "folder", "is_dir": true, "size": null}]);
    for listing in [first, second] {
        let listing: Value =
            serde_json::from_str(&listing.expect("list local root"))
                .expect("entry JSON");
        assert_eq!(listing, expected);
    }
    assert_eq!(picks.length(), 1);
    restore
        .call0(&JsValue::UNDEFINED)
        .expect("restore browser globals");
}

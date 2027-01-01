use crate::drivers::adapters::{JsFolderPicker, JsStorageConnector};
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

fn install_browser_globals() -> (Function, Array, Array, JsValue) {
    let fixture: Array = Function::new_with_args(
        "directory",
        r#"
    const names = [
        'Window', 'location', 'history', 'sessionStorage', 'fetch', 'showDirectoryPicker'
    ];
    const saved = names.map(name => Object.getOwnPropertyDescriptor(globalThis, name));
    const tabs = [new Map(), new Map()];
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
        tab: 0,
        getItem(key) { return tabs[this.tab].get(key) ?? null; },
        setItem(key, value) {
            if (this.failWrites) throw new Error('test storage denied');
            tabs[this.tab].set(key, value);
        },
        removeItem(key) { tabs[this.tab].delete(key); }
    };
    const fetch = async request => {
        const url = new URL(request.url);
        requests.push(url.pathname);
        if (url.hostname === 'login.microsoftonline.com' && url.pathname.endsWith('/token')) {
            if (location.href !== 'https://host.example/callback' || tabs[storage.tab].size !== 0) {
                throw new Error('callback not cleared before exchange');
            }
            const client = new URLSearchParams(await request.text()).get('client_id');
            const scope = client === 'dbdb7e73-83aa-4dbc-8f91-8bd20f5740eb'
                ? 'Sites.FullControl.All Files.ReadWrite'
                : 'Files.ReadWrite';
            return Response.json({ access_token: 'test-access', token_type: 'Bearer', expires_in: 3600, scope });
        }
        if (url.hostname === 'graph.microsoft.com') {
            if (url.pathname === '/v1.0/drives/receipt-drive/items/receipt-folder') {
                return Response.json({ folder: {} });
            }
            if (url.pathname === '/v1.0/drives/receipt-drive/items/receipt-folder/permissions' && request.method === 'POST') {
                return Response.json({ id: 'graph-permission' }, { status: 201 });
            }
            if (url.pathname.endsWith('/children')) {
                return Response.json({ value: [{ name: 'bytes.dat', size: 3 }] });
            }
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
    for identity in [String::new(), "a".repeat(257)] {
        assert_eq!(
            error_name(
                JsStorageConnector::new(local_config, identity)
                    .expect_err("invalid identity"),
            ),
            "SetupError"
        );
    }
    let local = |identity: &str| {
        JsStorageConnector::new(local_config, identity.into())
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
        error_name(first.complete_redirect().await.expect_err("no redirect")),
        "NotSupportedError"
    );
    assert_eq!(picks.length(), 0);
    assert_eq!(
        error_name(
            driver
                .mount_workspace(
                    "drive".into(),
                    "drive".into(),
                    &JsStorageConnector::new(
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
            JsStorageConnector::new(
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
    restore
        .call0(&JsValue::UNDEFINED)
        .expect("restore browser globals");
}

#[wasm_bindgen_test]
async fn picker_returns_mount_config_and_grant_receipt_after_setup() {
    let (restore, requests, _, _) = install_browser_globals();
    assert_eq!(
        error_name(
            JsFolderPicker::new(
                r#"{"type":"onedrive","client_id":"test-client"}"#,
                "test-record".into(),
            )
            .expect_err("full OneDrive mode does not provide a folder picker"),
        ),
        "NotSupportedError"
    );
    let storage_page = || {
        JsStorageConnector::new(
            r#"{"type":"onedrive","client_id":"test-client"}"#,
            "test-record".into(),
        )
        .expect("storage connector")
    };
    let picker_page = |mount_client_id: &str| {
        let config = serde_json::json!({
            "type": "onedrive",
            "client_id": mount_client_id,
            "setup_client_id": "dbdb7e73-83aa-4dbc-8f91-8bd20f5740eb",
            "access": { "mode": "selected" },
        });
        JsFolderPicker::new(&config.to_string(), "test-record".into())
            .expect("folder picker")
    };
    let mount_client_id = "9eabcbd4-ce09-4a05-aa51-87f0139e81df";
    let storage_url = storage_page()
        .begin_redirect(REDIRECT)
        .await
        .expect("begin storage sign-in");
    let picker_url = picker_page(mount_client_id)
        .begin_redirect(REDIRECT)
        .await
        .expect("begin setup sign-in");
    let declined =
        callback(&picker_url).replace("code=test-code", "error=access_denied");
    navigate_to_callback(&declined);
    assert_eq!(
        error_name(
            storage_page()
                .complete_redirect()
                .await
                .expect_err("storage must not accept a picker callback")
        ),
        "InvalidCallbackError"
    );
    assert_eq!(
        error_name(
            picker_page(mount_client_id)
                .complete_redirect()
                .await
                .expect_err("consent declined")
        ),
        "DeclinedError"
    );
    assert_eq!(requests.length(), 0);

    navigate_to_callback(&callback(&storage_url));
    let connector = storage_page();
    connector
        .complete_redirect()
        .await
        .expect("picker completion did not consume storage continuation");

    let picker_url = picker_page(mount_client_id)
        .begin_redirect(REDIRECT)
        .await
        .expect("restart setup sign-in");
    let picker_callback = callback(&picker_url);
    navigate_to_callback(&picker_callback);
    let session = global("sessionStorage");
    assert!(
        Reflect::set(&session, &"tab".into(), &1.into())
            .expect("switch to another tab")
    );
    assert_eq!(
        error_name(
            picker_page(mount_client_id)
                .complete_redirect()
                .await
                .expect_err("callback belongs to the original tab")
        ),
        "InvalidCallbackError"
    );
    assert!(
        Reflect::set(&session, &"tab".into(), &0.into())
            .expect("return to the original tab")
    );
    assert_eq!(
        error_name(
            picker_page("d123cbd4-ce09-4a05-aa51-87f0139e81df")
                .complete_redirect()
                .await
                .expect_err("wrong mount app")
        ),
        "InvalidCallbackError"
    );
    assert_eq!(requests.length(), 1);
    let picker = picker_page(mount_client_id);
    picker
        .complete_redirect()
        .await
        .expect("finish setup sign-in");
    navigate_to_callback(&picker_callback);
    assert_eq!(
        error_name(
            picker_page(mount_client_id)
                .complete_redirect()
                .await
                .expect_err("picker callback already consumed")
        ),
        "InvalidCallbackError"
    );
    assert_eq!(requests.length(), 2);

    let selection = picker
        .select(r#"["receipt-drive","receipt-folder"]"#, false)
        .await
        .expect("grant access with setup credential");
    let selection: serde_json::Value =
        serde_json::from_str(&selection).expect("selection JSON");
    assert_eq!(selection["permission_id"], "graph-permission");
    assert_eq!(selection["config"]["type"], "onedrive");
    assert_eq!(selection["config"]["client_id"], mount_client_id);
    assert_eq!(
        selection["config"]["access"],
        serde_json::json!({
            "mode": "selected",
            "drive_id": "receipt-drive",
            "item_id": "receipt-folder",
        })
    );
    assert!(selection["config"].get("setup_client_id").is_none());
    assert_eq!(requests.length(), 4);

    let listing = connector.read_dir("").await.expect("list storage root");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&listing)
            .expect("entry JSON"),
        serde_json::json!([{"name": "bytes.dat", "is_dir": false, "size": 3}])
    );
    assert_eq!(
        error_name(
            connector
                .read_dir("../outside")
                .await
                .expect_err("not a storage-relative path")
        ),
        "InvalidPathError"
    );

    restore
        .call0(&JsValue::UNDEFINED)
        .expect("restore browser globals");
}

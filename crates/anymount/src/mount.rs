use crate::domain::{Config, Mount, MountError as DomainMountError};
use crate::drivers::{NoDefaultDriver, init_driver};

/// Creates a connector and mounts the selected configuration.
///
/// # Errors
///
/// Propagates driver selection and mount errors.
pub async fn mount(config: &Config) -> Result<Box<dyn Mount>, MountError> {
    init_driver(config.driver.as_deref())?
        .mount(&config.mount)
        .await
        .map_err(MountError::from)
}

#[derive(Debug, thiserror::Error)]
pub enum MountError {
    #[error(transparent)]
    DriverSelection(#[from] NoDefaultDriver),

    #[error("failed to mount: {0}")]
    CannotMount(#[from] DomainMountError),
}

#[cfg(test)]
mod tests {
    use super::mount;
    use std::path::PathBuf;

    use crate::domain::{Config, MountConfig};
    use crate::test_utils::mocks::{EmptyStorageConfig, NoOpDriverConfig};
    #[tokio::test]
    async fn mounts_with_an_explicit_driver() {
        let config = Config {
            driver: Some(Box::new(NoOpDriverConfig)),
            mount: MountConfig {
                name: "workspace".to_owned(),
                path: PathBuf::from("workspace"),
                storage: Box::new(EmptyStorageConfig),
            },
        };

        let mount = mount(&config).await.expect("mount should succeed");

        assert_eq!(mount.name(), "no-op");
    }
}

#[cfg(all(test, target_arch = "wasm32"))]
mod browser_tests {
    use crate::{
        domain::{Config, MountConfig, MountError, StorageConfig},
        drivers::{adapters::JsStorageConnector, browser::BrowserDriverApi},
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
        const entries = new Map();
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
                MountError::CannotMountAtPath { path, message }
            )) if path == config.mount.path
                && message == "missing input for local storage: directory handle"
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
            error_name(
                first.complete_redirect().await.expect_err("no redirect")
            ),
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
    fn shared_read_helpers_are_available() {
        let config: Box<dyn StorageConfig> = serde_json::from_str(
            r#"{"type":"local","path":"root:123e4567-e89b-42d3-a456-426614174000/folder"}"#,
        )
        .expect("local storage configuration is registered");
        let _ = config;
        let _read_file_at = crate::read_file_at::<dyn crate::Storage>;
    }

    #[wasm_bindgen_test]
    async fn registered_onedrive_can_prepare_redirect_and_mount() {
        let storage: Box<dyn StorageConfig> = serde_json::from_str(
            r#"{"type":"onedrive","client_id":"test-app","access_token":"test-token"}"#,
        )
        .expect("OneDrive is registered in Wasm");
        let connector = storage.create_connector("drive".into());
        let redirect = connector
            .authorization()
            .and_then(|authorization| authorization.redirect())
            .expect("OneDrive supports redirect authorization")
            .begin_redirect("https://app.example/callback")
            .await
            .expect("prepare redirect without network access");
        let url = url::Url::parse(&redirect.authorization_url)
            .expect("authorization URL");
        assert!(
            url.query_pairs()
                .any(|(key, value)| key == "code_challenge_method"
                    && value == "S256")
        );

        let config = Config {
            mount: MountConfig {
                name: "drive".into(),
                path: "drive".into(),
                storage,
            },
            driver: None,
        };
        let mount = crate::mount(&config).await.expect("mount OneDrive");
        assert!(mount.is_connected());
    }

    #[wasm_bindgen_test]
    async fn discovered_provider_opens_and_saves_without_browser_specific_setup()
     {
        let catalog = js_sys::JSON::stringify(
            &JsStorageConnector::storage_kinds().expect("get storage kinds"),
        )
        .expect("encode catalog");
        let catalog: Vec<serde_json::Value> =
            serde_json::from_str(&String::from(catalog))
                .expect("storage catalog");
        assert!(catalog.iter().map(|row| row["kind"].as_str()).eq([
            Some("empty"),
            Some("local"),
            Some("onedrive"),
            Some("test-memory"),
        ]));
        let kind = catalog
            .iter()
            .find(|row| row["kind"] == "test-memory")
            .expect("discover test provider");
        assert!(catalog.contains(&serde_json::json!({
            "kind": "local",
            "fields": [{"type": "directory", "key": "path", "label": "Folder"}]
        })));
        assert!(catalog.contains(&serde_json::json!({
            "kind": "empty",
            "fields": []
        })));
        assert!(catalog.contains(&serde_json::json!({
            "kind": "onedrive",
            "fields": [{
                "type": "text",
                "key": "client_id",
                "label": "Microsoft application (client) ID"
            }]
        })));
        let mut config = serde_json::Map::new();
        config.insert("type".into(), kind["kind"].clone());
        config.insert(
            kind["fields"][0]["key"].as_str().expect("field").into(),
            "seed note".into(),
        );
        let connector = JsStorageConnector::new(
            &serde_json::Value::Object(config).to_string(),
            "third".into(),
        )
        .expect("construct discovered connector");
        let driver = BrowserDriverApi::new();
        driver
            .mount_workspace("third".into(), "third".into(), &connector)
            .await
            .expect("mount discovered provider");
        let file = || "anymount-note.txt".into();
        assert_eq!(
            driver
                .read_text("third".into(), file())
                .await
                .expect("read seed"),
            "seed note"
        );
        driver
            .write_text("third".into(), file(), "edited".into())
            .await
            .expect("save note");
        assert_eq!(
            driver
                .read_text("third".into(), file())
                .await
                .expect("read updated note"),
            "edited"
        );
    }
}

use super::*;
use crate::test_utils::mocks::{BytesWriter, FakeWriter};

type DefaultStorage = OneDriveStorage<OneDriveTokenSource, UreqHttpGet>;

fn storage_path(value: impl Into<PathBuf>) -> StoragePath {
    StoragePath::try_from(value.into())
        .expect("test storage path should be valid")
}

fn storage_with_response(
    status: u16,
    body: &[u8],
) -> OneDriveStorage<StubToken, MockHttpGet> {
    OneDriveStorage::<StubToken, MockHttpGet> {
        root: PathBuf::from("/"),
        endpoint: "https://example.com".into(),
        token: std::sync::Arc::new(StubToken("test".into())),
        fetch: std::sync::Arc::new(MockHttpGet {
            status,
            body: body.to_vec(),
        }),
    }
}

#[test]
fn http_status_and_range_body_are_preserved() {
    use std::io::{Read, Write};
    let listener =
        std::net::TcpListener::bind("127.0.0.1:0").expect("bind server");
    let address = listener.local_addr().expect("server address");
    let server = std::thread::spawn(move || {
        for (status, body) in [
            ("416 Range Not Satisfiable", Vec::new()),
            ("200 OK", vec![42u8; 100_000]),
        ] {
            let (mut stream, _) = listener.accept().expect("accept request");
            let mut request = [0; 2048];
            let _ = stream.read(&mut request).expect("read request");
            write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).expect("response headers");
            let _ = stream.write_all(&body);
        }
    });
    let url = format!("http://{address}/file");
    let client = UreqHttpGet::new();
    let (status, _) = client
        .get(&url, &[("Range", "bytes=0-1")])
        .expect("status response");
    assert_eq!(status, 416);
    let (status, body) = client
        .get(&url, &[("Range", "bytes=0-1")])
        .expect("range response");
    assert_eq!(status, 200);
    assert_eq!(body.len(), crate::domain::MAX_READ_FILE_AT_RANGE_SIZE + 1);
    server.join().expect("server thread");
}

#[tokio::test(flavor = "current_thread")]
async fn async_operations_preserve_unavailable_errors() {
    let storage = storage_with_response(503, b"temporarily unavailable");
    assert!(matches!(
        Storage::read_dir(&storage, StoragePath::root()).await,
        Err(ReadDirError::Unavailable { message }) if message == "temporarily unavailable"
    ));
    assert!(matches!(
        Storage::read_file_at(&storage, storage_path("file"), &mut BytesWriter(Vec::new()), 0..1).await,
        Err(ReadFileAtError::Unavailable { message }) if message == "temporarily unavailable"
    ));
}

#[test]
fn config_without_token_is_not_authenticated() {
    let config = OneDriveConfig {
        root: PathBuf::from("/"),
        endpoint: "https://graph.microsoft.com/v1.0".into(),
        access_token: None,
        refresh_token: None,
        client_id: None,
        token_expiry_buffer_secs: None,
    };
    let Err(error) = config.connect() else {
        panic!("config should fail")
    };
    assert!(matches!(
        error,
        ConnectStorageError::NotAuthenticated { kind: "onedrive" }
    ));
}

#[tokio::test(flavor = "current_thread")]
async fn storage_config_deserializes_and_reports_missing_authorization() {
    let config: Box<dyn StorageConfig> = toml::from_str(
        r#"
type = "onedrive"
root = "/"
endpoint = "https://graph.microsoft.com/v1.0"
"#,
    )
    .expect("deserialize OneDrive config");

    let connector = config
        .create_connector("workspace".to_owned())
        .expect("create OneDrive connector");
    assert!(matches!(
        connector.connect().await,
        Err(ConnectStorageError::NotAuthenticated { kind: "onedrive" })
    ));
}

#[test]
fn config_ok_with_refresh_token_without_client_id() {
    let config = OneDriveConfig {
        root: PathBuf::from("/"),
        endpoint: "https://graph.microsoft.com/v1.0".into(),
        access_token: None,
        refresh_token: Some("rt".into()),
        client_id: None,
        token_expiry_buffer_secs: None,
    };
    let r = config.connect();
    assert!(r.is_ok());
}

#[test]
fn config_ok_with_refresh_token_and_client_id() {
    let config = OneDriveConfig {
        root: PathBuf::from("/"),
        endpoint: "https://graph.microsoft.com/v1.0".into(),
        access_token: None,
        refresh_token: Some("rt".into()),
        client_id: Some("cid".into()),
        token_expiry_buffer_secs: None,
    };
    let r = config.connect();
    assert!(r.is_ok());
}

#[test]
fn config_ok_with_valid_access_token() {
    let payload_b64 = "eyJleHAiOjI1MDAwMDAwMDB9"; // exp far in future
    let token = format!("h.{}.sig", payload_b64);
    let config = OneDriveConfig {
        root: PathBuf::from("/"),
        endpoint: "https://graph.microsoft.com/v1.0".into(),
        access_token: Some(token),
        refresh_token: None,
        client_id: None,
        token_expiry_buffer_secs: None,
    };
    let r = config.connect();
    assert!(r.is_ok());
}

#[test]
fn config_fails_expired_access_token_without_refresh() {
    // Valid JWT with exp in the past so jwt_expires_at returns Some(past time).
    let token =
        "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJleHAiOjEwMDAwMDAwMDB9.c2ln";
    let config = OneDriveConfig {
        root: PathBuf::from("/"),
        endpoint: "https://graph.microsoft.com/v1.0".into(),
        access_token: Some(token.to_string()),
        refresh_token: None,
        client_id: None,
        token_expiry_buffer_secs: None,
    };
    let r = config.connect();
    let Err(e) = r else {
        panic!("expected config to fail")
    };
    assert!(e.to_string().contains("expired"));
}

#[test]
fn connector_lazily_shares_token_source_only_with_its_own_handles() {
    let config = OneDriveConfig {
        root: PathBuf::from("/"),
        endpoint: "https://graph.microsoft.com/v1.0".into(),
        access_token: None,
        refresh_token: Some("rt".into()),
        client_id: None,
        token_expiry_buffer_secs: None,
    };
    let connector = OneDriveConnector::new(config.clone());
    let other_connector = OneDriveConnector::new(config);
    assert!(connector.storage.lock().is_none());

    let first = connector.open().expect("open first storage handle");
    let second = connector.open().expect("open second storage handle");
    let other = other_connector.open().expect("open independent handle");

    assert!(Arc::ptr_eq(&first.token, &second.token));
    assert!(!Arc::ptr_eq(&first.token, &other.token));
}

#[test]
fn path_to_graph_segment() {
    assert_eq!(
        DefaultStorage::path_to_graph_segment(&PathBuf::from("")),
        ""
    );
    assert_eq!(
        DefaultStorage::path_to_graph_segment(&PathBuf::from(".")),
        ""
    );
    assert_eq!(
        DefaultStorage::path_to_graph_segment(&PathBuf::from("/.")),
        ""
    );
    assert_eq!(
        DefaultStorage::path_to_graph_segment(&PathBuf::from("Docs")),
        "/Docs"
    );
    assert!(
        DefaultStorage::path_to_graph_segment(&PathBuf::from("a/b"))
            .contains("a")
    );
    assert!(
        DefaultStorage::path_to_graph_segment(&PathBuf::from("Docs\\File.pdf"))
            .contains("Docs")
    );
    assert!(
        DefaultStorage::path_to_graph_segment(&PathBuf::from(
            "La Desertica.pdf"
        ))
        .contains("%20")
    );
    assert!(
        DefaultStorage::path_to_graph_segment(&PathBuf::from("a/b/c"))
            .contains("a")
    );
}

#[test]
fn parse_last_modified_valid() {
    let t = parse_last_modified("2024-01-01T00:00:00Z");
    assert!(t > UNIX_EPOCH);
}

#[test]
fn parse_last_modified_invalid() {
    let t = parse_last_modified("not-a-date");
    assert_eq!(t, UNIX_EPOCH);
}

#[test]
fn parse_last_modified_empty() {
    let t = parse_last_modified("");
    assert_eq!(t, UNIX_EPOCH);
}

struct StubToken(String);

// private test util: Supplies a token in OneDrive tests.
impl BearerToken for StubToken {
    fn access_token(&self) -> Result<String> {
        Ok(self.0.clone())
    }
}

struct MockHttpGet {
    status: u16,
    body: Vec<u8>,
}

// private test util: Supplies HTTP responses in OneDrive tests.
impl HttpGet for MockHttpGet {
    fn get(
        &self,
        _url: &str,
        _headers: &[(&str, &str)],
    ) -> Result<(u16, Vec<u8>)> {
        Ok((self.status, self.body.clone()))
    }
}

#[test]
fn read_dir_returns_entry_from_mock() {
    let list_json = br#"{"value":[{"name":"f.txt","size":100,"lastModifiedDateTime":"2024-01-01T00:00:00Z"}]}"#;
    let storage = storage_with_response(200, list_json);
    let iter = storage
        .read_dir(StoragePath::root())
        .expect("mock directory listing should succeed");
    let entries: Vec<_> = iter.collect();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].file_name(), "f.txt");
    assert_eq!(entries[0].size(), Some(100));
    assert!(!entries[0].is_dir());
}

#[test]
fn read_dir_http_failure_returns_list_error() {
    let storage = storage_with_response(500, b"boom");
    let result = storage.read_dir(StoragePath::root());
    let Err(err) = result else {
        panic!("list should fail")
    };

    assert!(matches!(err, ReadDirError::Unavailable { .. }));
}

#[tokio::test(flavor = "current_thread")]
async fn async_range_returns_backend_bytes_and_rejects_invalid_ranges() {
    let storage = storage_with_response(206, &[1, 2, 3]);
    let path = storage_path("f");
    let mut writer = FakeWriter::new();
    let count =
        Storage::read_file_at(&storage, path.clone(), &mut writer, 10..12)
            .await
            .expect("range");
    assert_eq!(count, 2);
    assert_eq!(writer.flat_bytes(), [1, 2]);
    assert!(
        Storage::read_file_at(&storage, path, &mut writer, 2..1)
            .await
            .is_err()
    );
}

#[tokio::test(flavor = "current_thread")]
async fn range_reads_honor_pending_partial_writes_and_current_position() {
    let storage = storage_with_response(206, b"2345");
    let mut writer = FakeWriter::new();
    writer.bytes.extend_from_slice(b"prefix:");
    writer.max_write = 1;
    writer.pending = true;
    let count = Storage::read_file_at(
        &storage,
        storage_path("file"),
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
    let storage = storage_with_response(206, b"2345");
    for zero in [false, true] {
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
        let error = Storage::read_file_at(
            &storage,
            storage_path("file"),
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
async fn read_file_at_writes_exact_range_from_mock() {
    let body: Vec<u8> = (0..5000).map(|i| (i % 256) as u8).collect();
    let storage = OneDriveStorage::<StubToken, MockHttpGet> {
        root: PathBuf::from("/"),
        endpoint: "https://example.com".into(),
        token: std::sync::Arc::new(StubToken("test".into())),
        fetch: std::sync::Arc::new(MockHttpGet {
            status: 206,
            body: body.clone(),
        }),
    };
    let mut writer = FakeWriter::new();
    storage
        .read_file_at(storage_path("f"), &mut writer, 0..5000)
        .await
        .expect("mock range read should succeed");
    assert_eq!(writer.total_bytes(), 5000);
    assert_eq!(writer.flat_bytes(), body);
}

#[tokio::test(flavor = "current_thread")]
async fn read_file_at_caps_at_range_when_mock_returns_more() {
    let body: Vec<u8> = (0..10_000).map(|i| (i % 256) as u8).collect();
    let storage = OneDriveStorage::<StubToken, MockHttpGet> {
        root: PathBuf::from("/"),
        endpoint: "https://example.com".into(),
        token: std::sync::Arc::new(StubToken("test".into())),
        fetch: std::sync::Arc::new(MockHttpGet { status: 206, body }),
    };
    let mut writer = FakeWriter::new();
    storage
        .read_file_at(storage_path("f"), &mut writer, 0..5000)
        .await
        .expect("mock range read should succeed");
    assert_eq!(writer.total_bytes(), 5000);
}

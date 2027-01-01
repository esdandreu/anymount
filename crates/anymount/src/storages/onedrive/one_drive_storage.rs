use super::{
    OneDriveAccess, OneDriveConfig, OneDriveConnector, drive_item_url,
    oauth_runtime::{DownloadBody, DownloadResponse},
    one_drive_connector,
    one_drive_write_session::OneDriveWriteSession,
};
use crate::domain::{
    AuthorizationError, DirEntry, DirStream, MAX_READ_FILE_AT_RANGE_SIZE,
    ReadDirError, ReadFileAtError, StartWriteFileError, Storage, StoragePath,
    WriteFileSession,
};
use futures::{
    StreamExt,
    io::{AsyncWrite, AsyncWriteExt},
};
use serde::Deserialize;
use std::{
    path::Component,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug)]
pub struct OneDriveStorage {
    root: String,
    endpoint: String,
    scoped_item_base: Option<String>,
    connector: OneDriveConnector,
}
pub fn new(
    config: &OneDriveConfig,
    connector: OneDriveConnector,
) -> OneDriveStorage {
    let mut root = String::new();
    for name in config.root.to_string_lossy().split(['/', '\\']) {
        if !matches!(name, "" | "." | "..") {
            root.push('/');
            root.push_str(&urlencoding::encode(name));
        }
    }
    let endpoint = config.endpoint.trim_end_matches('/');
    let scoped_item_base = match &config.access {
        OneDriveAccess::Full => None,
        OneDriveAccess::AppFolder => {
            Some(format!("{endpoint}/me/drive/special/approot"))
        }
        OneDriveAccess::Selected { drive_id, item_id } => {
            Some(drive_item_url(endpoint, drive_id, item_id, ""))
        }
    };
    OneDriveStorage {
        root,
        endpoint: endpoint.into(),
        scoped_item_base,
        connector,
    }
}

impl OneDriveStorage {
    fn item_url(&self, path: &StoragePath, suffix: &str) -> String {
        let mut url = match &self.scoped_item_base {
            Some(base) => {
                let mut url = String::with_capacity(base.len() + suffix.len());
                url.push_str(base);
                url
            }
            None => format!("{}/me/drive/root", self.endpoint),
        };
        if !self.root.is_empty() || !path.as_path().as_os_str().is_empty() {
            url.push(':');
            url.push_str(&self.root);
            for component in path.as_path().components() {
                if let Component::Normal(name) = component {
                    url.push('/');
                    url.push_str(&urlencoding::encode(&name.to_string_lossy()));
                }
            }
            if self.scoped_item_base.is_none() || !suffix.is_empty() {
                url.push(':');
            }
        }
        url.push_str(suffix);
        url
    }
    async fn graph_get(
        &self,
        url: &str,
    ) -> Result<oauth2::HttpResponse, AuthorizationError> {
        let credential = self.connector.request_credentials(None).await?;
        let response = self
            .get_graph_metadata(url, credential.token.as_ref())
            .await?;
        if response.status() != 401 {
            return Ok(response);
        }
        let credential = self
            .connector
            .request_credentials(Some(credential.generation))
            .await?;
        let response = self
            .get_graph_metadata(url, credential.token.as_ref())
            .await?;
        if response.status() == 401 {
            self.connector.reject_credentials(credential.generation);
            return Err(AuthorizationError::SignInRequired);
        }
        Ok(response)
    }
    async fn get_graph_metadata(
        &self,
        url: &str,
        token: &str,
    ) -> Result<oauth2::HttpResponse, AuthorizationError> {
        let request = oauth2::http::Request::builder()
            .uri(url)
            .method("GET")
            .header("Authorization", format!("Bearer {token}"))
            .body(Vec::new())
            .map_err(|_| AuthorizationError::Setup)?;
        one_drive_connector::runtime(&self.connector)
            .request(request)
            .await
    }
    async fn download(
        &self,
        url: &str,
        range: Option<&str>,
    ) -> Result<DownloadResponse, AuthorizationError> {
        let mut request =
            oauth2::http::Request::builder().uri(url).method("GET");
        if let Some(range) = range {
            request = request.header("Range", range);
        }
        let request = request
            .body(Vec::new())
            .map_err(|_| AuthorizationError::Setup)?;
        one_drive_connector::runtime(&self.connector)
            .download(request)
            .await
    }
    async fn directory_page(
        &self,
        url: &str,
    ) -> Result<GraphChildrenResponse, ReadDirError> {
        let response = self.graph_get(url).await?;
        if response.status() != 200 {
            return Err(read_dir_status(response.status().as_u16()));
        }
        serde_json::from_slice(response.body()).map_err(|_| {
            ReadDirError::Unknown {
                message: "invalid OneDrive directory metadata".into(),
            }
        })
    }

    async fn download_url(
        &self,
        path: &StoragePath,
    ) -> Result<String, ReadFileAtError> {
        let metadata = self.graph_get(&self.item_url(path, "")).await?;
        match metadata.status().as_u16() {
            200 => {}
            404 => return Err(ReadFileAtError::NotFound),
            status => return Err(read_status(status)),
        }
        let metadata: DownloadMetadata =
            serde_json::from_slice(metadata.body()).map_err(|_| {
                ReadFileAtError::Unknown {
                    message: "OneDrive download URL unavailable".into(),
                }
            })?;
        safe_download_url(&metadata.download_url)?;
        Ok(metadata.download_url)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphDriveItem {
    name: String,
    size: Option<u64>,
    folder: Option<serde_json::Value>,
    last_modified_date_time: Option<String>,
}
#[derive(Deserialize)]
struct GraphChildrenResponse {
    value: Vec<GraphDriveItem>,
    #[serde(rename = "@odata.nextLink")]
    next_link: Option<String>,
}
#[derive(Deserialize)]
struct DownloadMetadata {
    #[serde(rename = "@microsoft.graph.downloadUrl")]
    download_url: String,
}

#[derive(Debug)]
struct OneDriveDirEntry {
    file_name: String,
    is_dir: bool,
    size: u64,
    accessed: SystemTime,
}
impl DirEntry for OneDriveDirEntry {
    fn file_name(&self) -> String {
        self.file_name.clone()
    }
    fn is_dir(&self) -> bool {
        self.is_dir
    }
    fn size(&self) -> Option<u64> {
        Some(self.size)
    }
    fn accessed(&self) -> Option<SystemTime> {
        Some(self.accessed)
    }
}
fn read_dir_status(status: u16) -> ReadDirError {
    match status {
        401 => AuthorizationError::SignInRequired.into(),
        403 => ReadDirError::PermissionDenied,
        404 => ReadDirError::NotFound,
        429 | 500..=599 => AuthorizationError::Temporary.into(),
        _ => ReadDirError::Unknown {
            message: "OneDrive directory response failed".into(),
        },
    }
}
fn read_status(status: u16) -> ReadFileAtError {
    match status {
        401 => AuthorizationError::SignInRequired.into(),
        403 => ReadFileAtError::PermissionDenied,
        416 => ReadFileAtError::RangeNotSatisfiable,
        429 | 500..=599 => AuthorizationError::Temporary.into(),
        _ => ReadFileAtError::Unknown {
            message: format!(
                "OneDrive download response failed (HTTP {status})"
            ),
        },
    }
}
fn safe_download_url(value: &str) -> Result<(), AuthorizationError> {
    let url = url::Url::parse(value).map_err(|_| AuthorizationError::Setup)?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(AuthorizationError::Setup);
    }
    Ok(())
}

fn content_range(
    headers: &oauth2::http::HeaderMap,
) -> Result<Option<&str>, ReadFileAtError> {
    let mut values =
        headers.get_all(oauth2::http::header::CONTENT_RANGE).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    value
        .to_str()
        .ok()
        .and_then(|value| value.split_once(' '))
        .filter(|(unit, _)| {
            unit.eq_ignore_ascii_case("bytes") && values.next().is_none()
        })
        .map(|(_, range)| Some(range))
        .ok_or_else(invalid_content_range)
}

fn range_number(value: &str) -> Option<u64> {
    if !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

fn partial_range(
    value: &str,
    start: u64,
    end: u64,
) -> Option<(u64, Option<u64>)> {
    let (interval, total) = value.split_once('/')?;
    let (first, last) = interval.split_once('-')?;
    let last = range_number(last)?;
    if range_number(first)? != start || last < start || last >= end {
        return None;
    }
    let total = if total == "*" {
        None
    } else {
        let total = range_number(total)?;
        if last >= total {
            return None;
        }
        Some(total)
    };
    Some((last + 1 - start, total))
}

fn invalid_content_range() -> ReadFileAtError {
    ReadFileAtError::Unknown {
        message: "invalid OneDrive Content-Range".into(),
    }
}

async fn write_full_response_range(
    mut body: DownloadBody,
    writer: &mut (dyn AsyncWrite + Unpin),
    range: std::ops::Range<u64>,
) -> Result<u64, ReadFileAtError> {
    let mut skip = range.start;
    let length = range.end - range.start;
    let mut written = 0;
    while written < length {
        let Some(chunk) = body.next().await else {
            break;
        };
        let chunk = chunk?;
        let start = skip.min(chunk.len() as u64) as usize;
        skip -= start as u64;
        let bytes = &chunk[start..];
        let count = (length - written).min(bytes.len() as u64) as usize;
        for part in bytes[..count].chunks(MAX_READ_FILE_AT_RANGE_SIZE) {
            writer
                .write_all(part)
                .await
                .map_err(ReadFileAtError::Write)?;
        }
        written += count as u64;
    }
    Ok(written)
}

#[async_trait::async_trait(?Send)]
impl Storage for OneDriveStorage {
    async fn read_dir(
        &self,
        path: StoragePath,
    ) -> Result<DirStream, ReadDirError> {
        let first = self
            .directory_page(&self.item_url(&path, "/children"))
            .await?;
        let storage = self.clone();
        let stream = futures::stream::unfold(
            (
                storage,
                first.next_link,
                std::collections::VecDeque::from(first.value),
            ),
            |(storage, mut next, mut entries)| async move {
                loop {
                    if let Some(item) = entries.pop_front() {
                        let accessed = item
                            .last_modified_date_time
                            .as_deref()
                            .and_then(|text| {
                                chrono::DateTime::parse_from_rfc3339(text).ok()
                            })
                            .map(SystemTime::from)
                            .unwrap_or(UNIX_EPOCH);
                        let entry: Box<dyn DirEntry> =
                            Box::new(OneDriveDirEntry {
                                file_name: item.name,
                                is_dir: item.folder.is_some(),
                                size: item.size.unwrap_or(0),
                                accessed,
                            });
                        return Some((Ok(entry), (storage, next, entries)));
                    }
                    let url = next.take()?;
                    if !url.starts_with(&format!("{}/", storage.endpoint)) {
                        return Some((
                            Err(AuthorizationError::Setup.into()),
                            (storage, None, entries),
                        ));
                    }
                    match storage.directory_page(&url).await {
                        Ok(page) => {
                            next = page.next_link;
                            entries = page.value.into();
                        }
                        Err(error) => {
                            return Some((
                                Err(error),
                                (storage, None, entries),
                            ));
                        }
                    }
                }
            },
        );
        Ok(Box::pin(stream))
    }
    async fn read_file_at(
        &self,
        path: StoragePath,
        writer: &mut (dyn AsyncWrite + Unpin),
        range: std::ops::Range<u64>,
    ) -> Result<u64, ReadFileAtError> {
        if range.start > range.end {
            return Err(ReadFileAtError::RangeNotSatisfiable);
        }
        if range.is_empty() {
            return Ok(0);
        }
        let mut download_url = self.download_url(&path).await?;
        let mut refreshed_url = false;
        let mut send_range = true;
        let mut offset = range.start;
        while offset < range.end {
            let end = offset
                + (range.end - offset).min(MAX_READ_FILE_AT_RANGE_SIZE as u64);
            let header =
                send_range.then(|| format!("bytes={offset}-{}", end - 1));
            let mut response =
                self.download(&download_url, header.as_deref()).await?;
            if matches!(response.status().as_u16(), 401 | 403) && !refreshed_url
            {
                refreshed_url = true;
                download_url = self.download_url(&path).await?;
                response =
                    self.download(&download_url, header.as_deref()).await?;
            }
            match response.status().as_u16() {
                200 if send_range && offset != 0 => {
                    return Err(ReadFileAtError::Unknown {
                        message: "server ignored range request".into(),
                    });
                }
                200 => {
                    offset += write_full_response_range(
                        response.into_body(),
                        writer,
                        offset..range.end,
                    )
                    .await?;
                    break;
                }
                206 if send_range => {}
                401 => {
                    return Err(ReadFileAtError::Unknown {
                        message: "OneDrive download URL rejected (HTTP 401)"
                            .into(),
                    });
                }
                416 if send_range => {
                    if let Some(value) = content_range(response.headers())?
                        && !value
                            .strip_prefix("*/")
                            .and_then(range_number)
                            .is_some_and(|total| offset >= total)
                    {
                        return Err(ReadFileAtError::RangeNotSatisfiable);
                    }
                    break;
                }
                status => return Err(read_status(status)),
            }
            let Some(value) = content_range(response.headers())? else {
                // CORS can hide Content-Range on a partial response.
                send_range = false;
                continue;
            };
            let (length, total) = partial_range(value, offset, end)
                .ok_or_else(invalid_content_range)?;
            let limit = length as usize;
            let mut body = response.into_body();
            let mut bytes = Vec::with_capacity(limit);
            while let Some(chunk) = body.next().await {
                let chunk = chunk?;
                if chunk.len() > limit - bytes.len() {
                    return Err(ReadFileAtError::Unknown {
                        message: "download exceeded requested range".into(),
                    });
                }
                bytes.extend_from_slice(&chunk);
            }
            if bytes.len() != limit {
                return Err(invalid_content_range());
            }
            writer
                .write_all(&bytes)
                .await
                .map_err(ReadFileAtError::Write)?;
            offset += bytes.len() as u64;
            if total == Some(offset) {
                break;
            }
        }
        Ok(offset - range.start)
    }

    async fn start_write_file(
        &self,
        path: StoragePath,
    ) -> Result<Box<dyn WriteFileSession + '_>, StartWriteFileError> {
        if path.as_path().as_os_str().is_empty() {
            return Err(StartWriteFileError::NotAFile);
        }
        if path
            .as_path()
            .iter()
            .any(|name| name.to_str().is_none_or(|name| name.contains('\\')))
        {
            return Err(StartWriteFileError::Failed {
                message: "invalid OneDrive file path".into(),
            });
        }
        let url = self.item_url(&path, "/content");
        Ok(Box::new(OneDriveWriteSession::new(&self.connector, url)))
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::{
        AuthorizationError, ReadDirError, ReadFileAtError, StartWriteFileError,
        Storage, StoragePath,
    };
    use crate::domain::{
        Authorization, MAX_READ_FILE_AT_RANGE_SIZE, WriteFileError,
    };
    use crate::storages::onedrive::{
        OneDriveAccess,
        test_utils::{
            FakeOAuthRuntime, config, connector, snapshot, token, with_runtime,
        },
    };
    use crate::test_utils::mocks::FakeWriter;
    use futures::{FutureExt, StreamExt, io::AsyncWriteExt};
    use serde_json::json;
    use std::path::PathBuf;

    #[tokio::test(flavor = "current_thread")]
    async fn scoped_mounts_address_only_the_app_or_selected_folder() {
        for (access, scope, base) in [
            (
                OneDriveAccess::AppFolder,
                "Files.ReadWrite.AppFolder",
                "https://graph.microsoft.com/v1.0/me/drive/special/approot",
            ),
            (
                OneDriveAccess::Selected {
                    drive_id: "b!drive".into(),
                    item_id: "item".into(),
                },
                "Files.SelectedOperations.Selected",
                "https://graph.microsoft.com/v1.0/drives/b%21drive/items/item",
            ),
        ] {
            let fake = FakeOAuthRuntime::new(1_000);
            let mut config = config();
            config.access = access;
            config.scopes = Some(vec![scope.into()]);
            config.binding =
                Some(config.resolve_binding(None).expect("binding"));
            let storage = with_runtime(config, "scoped".into(), fake.runtime())
                .expect("connector")
                .connect()
                .expect("stored scoped grant");

            fake.push_json(200, json!({"value":[]}));
            assert!(storage.read_dir(StoragePath::root()).await.is_ok());
            let mut writer = Vec::new();
            fake.push_json(403, json!({}));
            assert!(matches!(
                storage.read_file_at(note_path(), &mut writer, 0..1).await,
                Err(ReadFileAtError::PermissionDenied)
            ));
            fake.push_json(201, json!({"size":1}));
            let mut upload =
                storage.start_write_file(note_path()).await.expect("start");
            upload.write_all(b"x").await.expect("stage");
            upload.close().await.expect("seal");
            upload.finish().await.expect("upload");

            let requests = fake.requests();
            assert_eq!(requests[0].url, format!("{base}/children"));
            assert_eq!(requests[1].url, format!("{base}:/Notes/Jan%201.txt"));
            assert_eq!(
                requests[2].url,
                format!("{base}:/Notes/Jan%201.txt:/content")
            );
        }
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

    #[tokio::test(flavor = "current_thread")]
    async fn safe_read_rejection_is_bounded_and_permission_is_not_sign_in() {
        let fake = FakeOAuthRuntime::new(1000);
        let owner = connector(&fake);
        let storage = owner.connect().expect("connect");
        fake.push_json(
            401,
            json!({"error":{"code":"InvalidAuthenticationToken"}}),
        );
        fake.push_json(200, token("new", Some("new-refresh")));
        fake.push_json(
            401,
            json!({"error":{"code":"InvalidAuthenticationToken"}}),
        );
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
        let owner = with_runtime(config, "record-one".into(), fake.runtime())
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
    async fn failed_recovery_never_reuses_the_rejected_unexpired_token() {
        let fake = FakeOAuthRuntime::new(1000);
        let owner = connector(&fake);
        let storage = owner.connect().expect("connection");
        fake.push_json(
            401,
            json!({"error":{"code":"InvalidAuthenticationToken"}}),
        );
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
        assert!(Authorization::retry_renewal(&owner));
        fake.push_json(
            200,
            token("recovered-access", Some("recovered-refresh")),
        );
        fake.push_json(200, json!({"value":[]}));
        let _ = storage
            .read_dir(StoragePath::root())
            .await
            .expect("recovered read");
        assert_eq!(snapshot(&owner)["refresh_token"], "recovered-refresh");
        assert_eq!(fake.requests().len(), 4);
        assert!(!owner.retry_renewal());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn browser_compatible_downloads_use_metadata_and_never_forward_bearer_tokens()
     {
        let fake = FakeOAuthRuntime::new(1000);
        let owner = connector(&fake);
        let storage = owner.connect().expect("connect");
        fake.push_json(200, json!({"@microsoft.graph.downloadUrl":"https://download.example/secret?ticket=secret-ticket"}));
        ranged_response(&fake, 206, "bytes 4-6/7", b"abc");
        let mut writer = Vec::new();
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
    async fn only_missing_metadata_reports_file_not_found() {
        let fake = FakeOAuthRuntime::new(1000);
        let storage = connector(&fake).connect().expect("connect");
        let path =
            StoragePath::try_from(PathBuf::from("note.txt")).expect("path");

        fake.push_body(404, Vec::new());
        assert!(matches!(
            storage
                .read_file_at(path.clone(), &mut Vec::new(), 0..1)
                .await,
            Err(ReadFileAtError::NotFound)
        ));

        download_metadata(&fake);
        fake.push_body(404, Vec::new());
        assert!(matches!(
            storage.read_file_at(path, &mut Vec::new(), 0..1).await,
            Err(ReadFileAtError::Unknown { .. })
        ));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn expired_download_url_is_refreshed_once_and_errors_are_redacted() {
        let fake = FakeOAuthRuntime::new(1000);
        let storage = connector(&fake).connect().expect("connect");
        fake.push_json(200, json!({"@microsoft.graph.downloadUrl":"https://download.example/old?secret=first"}));
        fake.push_body(403, b"secret response".to_vec());
        fake.push_json(200, json!({"@microsoft.graph.downloadUrl":"https://download.example/new?secret=second"}));
        fake.push_body(403, b"secret response".to_vec());
        let mut writer = Vec::new();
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
            if status == 206 {
                ranged_response(&fake, status, "bytes 0-2/6", data);
            } else {
                fake.push_body(status, data.to_vec());
            }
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
                request.headers.iter().any(|(name, value)| {
                    name == "range" && value == expected
                })
            );
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn range_stops_at_confirmed_eof_after_a_partial() {
        let fake = FakeOAuthRuntime::new(1000);
        let storage = connector(&fake).connect().expect("connect");
        download_metadata(&fake);
        ranged_response(&fake, 206, "bytes 2-3/*", b"cd");
        ranged_response(&fake, 416, "bytes */4", b"diagnostic");
        let mut writer = FakeWriter::new();
        assert_eq!(
            storage
                .read_file_at(StoragePath::root(), &mut writer, 2..6)
                .await
                .expect("range"),
            2
        );
        assert_eq!(writer.flat_bytes(), b"cd");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn missing_content_range_resumes_only_from_a_full_response() {
        for status in [200, 206] {
            let fake = FakeOAuthRuntime::new(1000);
            let storage = connector(&fake).connect().expect("connect");
            download_metadata(&fake);
            ranged_response(&fake, 206, "bytes 2-3/*", b"cd");
            fake.push_body(206, b"unverified".to_vec());
            fake.push_body(status, b"abcdefgh".to_vec());
            let mut writer = FakeWriter::new();
            let result = storage
                .read_file_at(StoragePath::root(), &mut writer, 2..6)
                .await;
            if status == 200 {
                assert_eq!(result.expect("range"), 4);
                assert_eq!(writer.flat_bytes(), b"cdef");
            } else {
                assert!(result.is_err());
                assert_eq!(writer.flat_bytes(), b"cd");
            }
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
        let size = MAX_READ_FILE_AT_RANGE_SIZE + 1;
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

    fn note_path() -> StoragePath {
        StoragePath::try_from(PathBuf::from("Notes/Jan 1.txt"))
            .expect("note path")
    }

    #[tokio::test(flavor = "current_thread")]
    async fn onedrive_write_creates_and_replaces_only_on_finish() {
        let fake = FakeOAuthRuntime::new(1_000);
        let mut config = config();
        config.root = PathBuf::from("My Files");
        let storage = with_runtime(config, "drive".into(), fake.runtime())
            .expect("connector")
            .connect()
            .expect("storage");
        assert!(matches!(
            storage.start_write_file(StoragePath::root()).await,
            Err(StartWriteFileError::NotAFile)
        ));

        for (index, (status, contents)) in [
            (201, &[0, 127, 255][..]),
            (200, b"x".as_slice()),
            (200, b"".as_slice()),
        ]
        .into_iter()
        .enumerate()
        {
            let mut session =
                storage.start_write_file(note_path()).await.expect("start");
            let (first, rest) = contents.split_at(contents.len().min(1));
            session.write_all(first).await.expect("stage first chunk");
            session.flush().await.expect("flush staged bytes");
            session
                .write_all(rest)
                .await
                .expect("stage remaining bytes");
            session.close().await.expect("seal input");
            assert!(session.write(b"late").await.is_err());
            assert_eq!(fake.requests().len(), index);

            fake.push_json(status, json!({"size": contents.len()}));
            session.finish().await.expect("upload");
            session.finish().await.expect("repeated finish");
            assert!(session.abort().await.is_err());
            let requests = fake.requests();
            assert_eq!(requests.len(), index + 1);
            let upload = &requests[index];
            assert_eq!(upload.method, "PUT");
            assert_eq!(
                upload.url,
                "https://graph.microsoft.com/v1.0/me/drive/root:/My%20Files/Notes/Jan%201.txt:/content"
            );
            assert_eq!(upload.body, contents);
            assert!(upload.headers.iter().any(|(name, value)| {
                name == "authorization" && value == "Bearer opaque-old-access"
            }));
            assert!(upload.headers.iter().any(|(name, value)| {
                name == "content-type" && value == "text/plain"
            }));
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn onedrive_write_discards_aborted_and_oversized_output_without_uploading()
     {
        let fake = FakeOAuthRuntime::new(1_000);
        let storage = connector(&fake).connect().expect("storage");
        let mut aborted =
            storage.start_write_file(note_path()).await.expect("start");
        aborted
            .write_all(b"previously staged")
            .await
            .expect("stage");
        aborted.abort().await.expect("abort");
        aborted.abort().await.expect("repeated abort");
        assert!(aborted.finish().await.is_err());

        let mut oversized =
            storage.start_write_file(note_path()).await.expect("start");
        oversized
            .write_all(&vec![0; 1024 * 1024])
            .await
            .expect("exact size limit");
        let error = oversized
            .write_all(b"x")
            .await
            .expect_err("over size limit");
        assert!(error.to_string().contains("limited to 1 MiB"));
        assert!(oversized.flush().await.is_err());
        assert!(oversized.finish().await.is_err());
        oversized.abort().await.expect("abort failed staging");

        let mut dropped =
            storage.start_write_file(note_path()).await.expect("start");
        dropped.write_all(b"discard on drop").await.expect("stage");
        drop(dropped);
        assert!(fake.requests().is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn onedrive_write_can_abort_while_finish_is_waiting_for_credentials()
    {
        let fake = FakeOAuthRuntime::new(1_000);
        let mut config = config();
        config.expires_at = Some(999);
        let owner = with_runtime(config, "drive".into(), fake.runtime())
            .expect("connector");
        let storage = owner.connect().expect("storage");
        let mut session =
            storage.start_write_file(note_path()).await.expect("start");
        session
            .write_all(b"discard before upload")
            .await
            .expect("stage");
        fake.push_json(200, token("renewed-access", None));
        assert!(session.finish().now_or_never().is_none());
        session.abort().await.expect("abort before upload starts");
        Authorization::settle_renewal(&owner).await;
        assert!(session.finish().await.is_err());
        let requests = fake.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "POST");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn onedrive_write_resumes_the_same_upload_after_finish_is_dropped() {
        let fake = FakeOAuthRuntime::new(1_000);
        let storage = connector(&fake).connect().expect("storage");
        let mut session =
            storage.start_write_file(note_path()).await.expect("start");
        session.write_all(b"pending upload").await.expect("stage");
        let response = fake.defer_response();
        assert!(session.finish().now_or_never().is_none());
        assert_eq!(fake.requests().len(), 1);
        assert!(session.abort().await.is_err());
        assert!(session.write(b"late").await.is_err());
        response
            .send(oauth2::http::Response::new(Vec::new()))
            .expect("reply");
        session.finish().await.expect("resume finish");
        assert_eq!(fake.requests().len(), 1);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn onedrive_write_reports_rejection_and_never_replays_an_unconfirmed_upload()
     {
        let fake = FakeOAuthRuntime::new(1_000);
        let storage = connector(&fake).connect().expect("storage");
        for status in [403, 404, 503] {
            let mut session =
                storage.start_write_file(note_path()).await.expect("start");
            fake.push_body(status, b"secret provider response".to_vec());
            let error = session.finish().await.expect_err("upload rejected");
            assert!(match status {
                403 => matches!(error, WriteFileError::PermissionDenied),
                404 => matches!(error, WriteFileError::NotFound),
                _ => matches!(error, WriteFileError::Unavailable { .. }),
            });
            assert!(!error.to_string().contains("secret provider response"));
        }

        let mut session =
            storage.start_write_file(note_path()).await.expect("start");
        session.write_all(b"do not replay").await.expect("stage");
        fake.push_error(AuthorizationError::Temporary);
        let first = session.finish().await.expect_err("upload not confirmed");
        assert!(matches!(first, WriteFileError::Unavailable { .. }));
        let second =
            session.finish().await.expect_err("retained finish result");
        assert_eq!(first.to_string(), second.to_string());
        assert_eq!(fake.requests().len(), 4);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn onedrive_write_reports_when_rejected_credentials_require_sign_in()
    {
        let fake = FakeOAuthRuntime::new(1_000);
        let storage = connector(&fake).connect().expect("storage");
        let mut session =
            storage.start_write_file(note_path()).await.expect("start");
        session.write_all(b"unsaved note").await.expect("stage");
        fake.push_json(401, json!({}));
        fake.push_json(400, json!({"error":"invalid_grant"}));
        assert!(matches!(
            session.finish().await,
            Err(WriteFileError::Authorization(
                AuthorizationError::SignInRequired
            ))
        ));
        assert_eq!(fake.requests().len(), 2);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn onedrive_write_refreshes_after_401_only_for_the_next_explicit_save()
     {
        let fake = FakeOAuthRuntime::new(1_000);
        let storage = connector(&fake).connect().expect("storage");
        let mut first =
            storage.start_write_file(note_path()).await.expect("start");
        first.write_all(b"rejected data").await.expect("stage");
        fake.push_json(401, json!({}));
        fake.push_json(200, token("renewed-access", None));
        assert!(matches!(
            first.finish().await,
            Err(WriteFileError::Unavailable { .. })
        ));
        assert_eq!(
            fake.requests()
                .iter()
                .map(|request| request.method.as_str())
                .collect::<Vec<_>>(),
            ["PUT", "POST"]
        );

        let mut second = storage
            .start_write_file(note_path())
            .await
            .expect("start fresh save");
        second.write_all(b"explicit save").await.expect("stage");
        fake.push_json(200, json!({}));
        second.finish().await.expect("upload with renewed grant");
        let requests = fake.requests();
        assert_eq!(requests[2].body, b"explicit save");
        assert!(requests[2].headers.iter().any(|(name, value)| {
            name == "authorization" && value == "Bearer renewed-access"
        }));
    }
}

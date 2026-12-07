//! Read-only OneDrive storage. Handles from one connector share credentials.

mod one_drive_connector;
#[doc(inline)]
pub use one_drive_connector::{
    OneDriveConnector, OneDriveStatus, RequestCredential,
};

use crate::domain::{
    AuthorizationError, ConnectStorageError, DirEntry, DirStream, ReadDirError,
    ReadFileAtError, Storage, StorageConfig, StorageConnector, StoragePath,
};
use futures::{
    StreamExt,
    io::{AsyncWrite, AsyncWriteExt},
};
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    path::{Component, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

pub const ANYMOUNT_AZURE_APP_CLIENT_ID: &str =
    "5970173e-1b75-4317-987d-6849236cc3df";
const DEFAULT_TOKEN_EXPIRY_BUFFER_SECS: u64 = 60;

/// Records the registration and resource to which the provider grant belongs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantBinding {
    pub provider: String,
    pub client_id: String,
    pub authority: String,
    pub resource: String,
}

/// Encodes OneDrive credentials directly in the host's local configuration.
///
/// Access tokens are opaque. Unknown expiry and absent refresh tokens are valid.
/// `client_id = None` retains the legacy built-in native app interpretation.
/// Browser hosts must supply their own correctly registered public SPA client.
#[derive(Clone, Deserialize, Serialize)]
pub struct OneDriveConfig {
    #[serde(default)]
    pub root: PathBuf,
    #[serde(default = "default_endpoint")]
    pub endpoint: String,
    pub access_token: Option<String>,
    pub refresh_token: Option<String>,
    pub client_id: Option<String>,
    pub token_expiry_buffer_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<GrantBinding>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub credential_generation: u64,
}
fn default_endpoint() -> String {
    "https://graph.microsoft.com/v1.0".into()
}
fn is_zero(value: &u64) -> bool {
    *value == 0
}
impl fmt::Debug for OneDriveConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OneDriveConfig")
            .field("credential_generation", &self.credential_generation)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}
impl OneDriveConfig {
    /// Creates an independent connector from the saved credentials.
    ///
    /// # Errors
    ///
    /// Rejects unsupported resource endpoints and mismatched grant bindings,
    /// or returns a setup error if the HTTP runtime cannot initialize.
    pub fn into_connector(
        self,
        identity: String,
    ) -> Result<OneDriveConnector, AuthorizationError> {
        OneDriveConnector::with_runtime(
            self,
            identity,
            crate::drivers::oauth::OAuthRuntime::new()?,
        )
    }
    fn expected_binding(&self) -> GrantBinding {
        GrantBinding {
            provider: "onedrive".into(),
            client_id: self
                .client_id
                .clone()
                .unwrap_or_else(|| ANYMOUNT_AZURE_APP_CLIENT_ID.into()),
            authority: "https://login.microsoftonline.com/common/oauth2/v2.0"
                .into(),
            resource: self.endpoint.trim_end_matches('/').into(),
        }
    }
    fn validate(&self) -> Result<(), AuthorizationError> {
        let endpoint = self.endpoint.trim_end_matches('/');
        if !matches!(
            endpoint,
            "https://graph.microsoft.com/v1.0"
                | "https://graph.microsoft.com/beta"
        ) {
            return Err(AuthorizationError::Setup);
        }
        if self
            .client_id
            .as_ref()
            .is_some_and(|id| id.trim().is_empty())
        {
            return Err(AuthorizationError::Setup);
        }
        if self
            .binding
            .as_ref()
            .is_some_and(|binding| binding != &self.expected_binding())
        {
            return Err(AuthorizationError::Setup);
        }
        Ok(())
    }
}
fn connect_error(error: AuthorizationError) -> ConnectStorageError {
    if error == AuthorizationError::SignInRequired {
        ConnectStorageError::NotAuthenticated { kind: "onedrive" }
    } else {
        ConnectStorageError::Failed {
            kind: "onedrive",
            message: error.to_string(),
        }
    }
}
#[typetag::serde(name = "onedrive")]
impl StorageConfig for OneDriveConfig {
    fn create_connector(
        &self,
        identity: String,
    ) -> Result<Arc<dyn StorageConnector>, AuthorizationError> {
        Ok(Arc::new(self.clone().into_connector(identity)?))
    }
}

#[derive(Clone, Debug)]
pub struct OneDriveStorage {
    root: String,
    endpoint: String,
    connector: OneDriveConnector,
}
impl OneDriveStorage {
    fn new(config: &OneDriveConfig, connector: OneDriveConnector) -> Self {
        let mut root = String::new();
        for name in config.root.to_string_lossy().split(['/', '\\']) {
            if !matches!(name, "" | "." | "..") {
                root.push('/');
                root.push_str(&urlencoding::encode(name));
            }
        }
        Self {
            root,
            endpoint: config.endpoint.trim_end_matches('/').into(),
            connector,
        }
    }
    fn item_url(&self, path: &StoragePath) -> String {
        let mut url = format!("{}/me/drive/root", self.endpoint);
        if self.root.is_empty() && path.as_path().as_os_str().is_empty() {
            return url;
        }
        url.push(':');
        url.push_str(&self.root);
        for component in path.as_path().components() {
            if let Component::Normal(name) = component {
                url.push('/');
                url.push_str(&urlencoding::encode(&name.to_string_lossy()));
            }
        }
        url.push(':');
        url
    }
    async fn graph_get(
        &self,
        url: &str,
    ) -> Result<oauth2::HttpResponse, AuthorizationError> {
        let credential = self.connector.request_credentials(None).await?;
        let response = self
            .get(url, Some(credential.token.as_ref()), None, None)
            .await?;
        if response.status() != 401 {
            return Ok(response);
        }
        let credential = self
            .connector
            .request_credentials(Some(credential.generation))
            .await?;
        let response = self
            .get(url, Some(credential.token.as_ref()), None, None)
            .await?;
        if response.status() == 401 {
            self.connector.reject_credentials(credential.generation);
            return Err(AuthorizationError::SignInRequired);
        }
        Ok(response)
    }
    async fn get(
        &self,
        url: &str,
        bearer: Option<&str>,
        range: Option<&str>,
        prefix_limit: Option<usize>,
    ) -> Result<oauth2::HttpResponse, AuthorizationError> {
        let mut builder =
            oauth2::http::Request::builder().uri(url).method("GET");
        if let Some(token) = bearer {
            builder =
                builder.header("Authorization", format!("Bearer {token}"));
        }
        if let Some(range) = range {
            builder = builder.header("Range", range);
        }
        if let Some(limit) = prefix_limit {
            builder = builder.extension(limit);
        }
        let request = builder
            .body(Vec::new())
            .map_err(|_| AuthorizationError::Setup)?;
        self.connector.runtime().request(request).await
    }
    async fn download(
        &self,
        url: &str,
        range: &str,
    ) -> Result<crate::drivers::oauth::DownloadResponse, AuthorizationError>
    {
        let request = oauth2::http::Request::builder()
            .uri(url)
            .method("GET")
            .header("Range", range)
            .body(Vec::new())
            .map_err(|_| AuthorizationError::Setup)?;
        self.connector.runtime().download(request).await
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
        let metadata = self.graph_get(&self.item_url(path)).await?;
        if metadata.status() != 200 {
            return Err(read_status(metadata.status().as_u16()));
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
pub struct OneDriveDirEntry {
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
        404 => ReadFileAtError::NotFound,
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

#[async_trait::async_trait(?Send)]
impl Storage for OneDriveStorage {
    async fn read_dir(
        &self,
        path: StoragePath,
    ) -> Result<DirStream, ReadDirError> {
        let first = self
            .directory_page(&format!("{}/children", self.item_url(&path)))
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
        let mut offset = range.start;
        while offset < range.end {
            let end = offset
                + (range.end - offset)
                    .min(crate::domain::MAX_READ_FILE_AT_RANGE_SIZE as u64);
            let header = format!("bytes={offset}-{}", end - 1);
            let mut response = self.download(&download_url, &header).await?;
            if matches!(response.status().as_u16(), 401 | 403) && !refreshed_url
            {
                refreshed_url = true;
                download_url = self.download_url(&path).await?;
                response = self.download(&download_url, &header).await?;
            }
            let status = response.status().as_u16();
            if status == 401 {
                return Err(ReadFileAtError::Unknown {
                    message: "OneDrive download URL rejected (HTTP 401)".into(),
                });
            }
            if status == 416 {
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
            if status != 200 && status != 206 {
                return Err(read_status(status));
            }
            if status == 200 && offset != 0 {
                return Err(ReadFileAtError::Unknown {
                    message: "server ignored range request".into(),
                });
            }
            let partial = if status == 206 {
                content_range(response.headers())?
                    .map(|value| {
                        partial_range(value, offset, end)
                            .ok_or_else(invalid_content_range)
                    })
                    .transpose()?
            } else {
                None
            };
            let mut body = response.into_body();
            if status == 200 {
                let mut remaining = range.end;
                while remaining > 0 {
                    let Some(chunk) = body.next().await else {
                        break;
                    };
                    let chunk = chunk?;
                    let count = chunk
                        .len()
                        .min(usize::try_from(remaining).unwrap_or(usize::MAX));
                    for part in chunk[..count]
                        .chunks(crate::domain::MAX_READ_FILE_AT_RANGE_SIZE)
                    {
                        writer
                            .write_all(part)
                            .await
                            .map_err(ReadFileAtError::Write)?;
                    }
                    offset += count as u64;
                    remaining -= count as u64;
                }
                break;
            }
            let limit =
                partial.map_or(end - offset, |(length, _)| length) as usize;
            let mut bytes = Vec::new();
            while let Some(chunk) = body.next().await {
                let chunk = chunk?;
                if chunk.len() > limit - bytes.len() {
                    return Err(ReadFileAtError::Unknown {
                        message: "download exceeded requested range".into(),
                    });
                }
                bytes.extend_from_slice(&chunk);
            }
            if partial.is_some() && bytes.len() != limit {
                return Err(invalid_content_range());
            }
            if bytes.is_empty() {
                break;
            }
            writer
                .write_all(&bytes)
                .await
                .map_err(ReadFileAtError::Write)?;
            offset += bytes.len() as u64;
            if partial.is_some_and(|(_, total)| total == Some(offset)) {
                break;
            }
        }
        Ok(offset - range.start)
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;

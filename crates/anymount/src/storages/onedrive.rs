//! Implements OneDrive storage and authorization.

mod authorization;
mod token_source;

use authorization::OneDriveAuthorization;
use chrono::{DateTime, Utc};
use futures::io::{AsyncWrite, AsyncWriteExt};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use thiserror::Error;
use token_source::{OneDriveTokenSource, jwt_expires_at};

use crate::domain::{AuthStorageError, StartedAuthorization};
use crate::domain::{
    AuthorizationError, ConnectStorageError, DirEntry, ReadDirError,
    ReadFileAtError, Storage, StorageConfig, StorageConnector, StoragePath,
};

/// Default buffer (seconds) before token expiry to trigger refresh when not set in config.
const DEFAULT_TOKEN_EXPIRY_BUFFER_SECS: u64 = 60;
const ANYMOUNT_AZURE_APP_CLIENT_ID: &str =
    "5970173e-1b75-4317-987d-6849236cc3df";

#[derive(Debug, Error)]
pub enum Error {
    #[error("invalid config: {message}")]
    InvalidConfig { message: String },

    #[error("token access failed")]
    Token {
        #[source]
        source: token_source::Error,
    },

    #[error("request failed for {url}")]
    Request {
        url: String,
        #[source]
        source: Box<ureq::Error>,
    },

    #[error("response body read failed for {url}: {source}")]
    ReadBody {
        url: String,
        #[source]
        source: std::io::Error,
    },

    #[error("list failed for {url} with status {status}: {body}")]
    ListFailed {
        url: String,
        status: u16,
        body: String,
    },

    #[error("list response invalid for {url}: {source}")]
    ListResponse {
        url: String,
        #[source]
        source: serde_json::Error,
    },

    #[error("download failed for {url} with status {status}: {body}")]
    DownloadFailed {
        url: String,
        status: u16,
        body: String,
    },
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Error)]
enum ConnectError {
    #[error("{message}")]
    InvalidConfig { message: &'static str },

    #[error("token access failed")]
    Token {
        #[source]
        source: token_source::Error,
    },
}

impl From<ConnectError> for ConnectStorageError {
    fn from(error: ConnectError) -> Self {
        Self::Failed {
            kind: "onedrive",
            message: error.to_string(),
        }
    }
}

fn response_message(body: &[u8]) -> String {
    String::from_utf8_lossy(body).into_owned()
}

fn read_dir_status_error(status: u16, body: &[u8]) -> ReadDirError {
    let message = response_message(body);
    match status {
        401 | 403 => ReadDirError::PermissionDenied,
        404 => ReadDirError::NotFound,
        429 | 500..=599 => ReadDirError::Unavailable { message },
        _ => ReadDirError::Unknown { message },
    }
}

fn read_file_at_status_error(status: u16, body: &[u8]) -> ReadFileAtError {
    let message = response_message(body);
    match status {
        401 | 403 => ReadFileAtError::PermissionDenied,
        404 => ReadFileAtError::NotFound,
        416 => ReadFileAtError::RangeNotSatisfiable,
        429 | 500..=599 => ReadFileAtError::Unavailable { message },
        _ => ReadFileAtError::Unknown { message },
    }
}

fn read_dir_backend_error(error: Error) -> ReadDirError {
    ReadDirError::Unknown {
        message: error.to_string(),
    }
}

fn read_file_at_backend_error(error: Error) -> ReadFileAtError {
    ReadFileAtError::Unknown {
        message: error.to_string(),
    }
}

/// Provides a bearer token for HTTP requests.
///
/// Implementations may refresh tokens; callers use the returned string
/// in an `Authorization: Bearer <token>` header.
///
/// # Errors
///
/// Returns an error string when the token cannot be obtained or refreshed.
pub trait BearerToken: Send + Sync + 'static {
    fn access_token(&self) -> Result<String>;
}

/// Fetches a URL with headers and returns status and full body.
///
/// Used by OneDrive storage to list and download; mockable for tests.
///
/// # Errors
///
/// Returns an error string on network failure or when the response cannot be read.
pub trait HttpGet: Send + Sync + 'static {
    fn get(
        &self,
        url: &str,
        headers: &[(&str, &str)],
    ) -> Result<(u16, Vec<u8>)>;
}

/// Production HTTP GET implementation using ureq.
pub struct UreqHttpGet;

impl UreqHttpGet {
    pub fn new() -> Self {
        Self
    }
}

impl Default for UreqHttpGet {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpGet for UreqHttpGet {
    fn get(
        &self,
        url: &str,
        headers: &[(&str, &str)],
    ) -> Result<(u16, Vec<u8>)> {
        let mut request = ureq::get(url);
        for (k, v) in headers {
            request = request.set(k, v);
        }
        let response = match request.call() {
            Ok(response) | Err(ureq::Error::Status(_, response)) => response,
            Err(source) => {
                return Err(Error::Request {
                    url: url.to_owned(),
                    source: Box::new(source),
                });
            }
        };
        let status = response.status();
        let reader = response.into_reader();
        let mut body = Vec::new();
        let is_range = headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("range"));
        let limit = if is_range {
            crate::domain::MAX_READ_FILE_AT_RANGE_SIZE as u64 + 1
        } else {
            u64::MAX
        };
        std::io::Read::read_to_end(
            &mut std::io::Read::take(reader, limit),
            &mut body,
        )
        .map_err(|source| Error::ReadBody {
            url: url.to_owned(),
            source,
        })?;
        Ok((status, body))
    }
}

impl BearerToken for OneDriveTokenSource {
    fn access_token(&self) -> Result<String> {
        OneDriveTokenSource::access_token(self)
            .map_err(|source| Error::Token { source })
    }
}

/// OneDrive storage configuration.
///
/// At least one of `access_token` or `refresh_token` must be set. If only
/// `access_token` is set it must not be expired. Optional `client_id` defaults
/// to the built-in Azure app when refreshing. Optional
/// `token_expiry_buffer_secs` defaults to 60.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct OneDriveConfig {
    pub root: PathBuf,
    pub endpoint: String,
    pub access_token: Option<String>,
    pub refresh_token: Option<String>,
    pub client_id: Option<String>,
    pub token_expiry_buffer_secs: Option<u64>,
}

impl OneDriveConfig {
    /// Validates the config and creates the storage.
    ///
    /// # Errors
    ///
    /// Returns `NotAuthenticated` when credentials are absent. Returns a
    /// connection failure when the configured credentials are unusable.
    pub fn connect(
        mut self,
    ) -> std::result::Result<OneDriveStorage, ConnectStorageError> {
        self.validate_credentials()?;
        let endpoint_len = self.endpoint.trim_end_matches('/').len();
        self.endpoint.truncate(endpoint_len);
        let token_source = OneDriveTokenSource::new(
            self.refresh_token,
            self.access_token,
            self.client_id,
            self.token_expiry_buffer_secs,
        )
        .map_err(|source| -> ConnectStorageError {
            ConnectError::Token { source }.into()
        })?;
        Ok(OneDriveStorage {
            root: self.root,
            endpoint: self.endpoint,
            token: Arc::new(token_source),
            fetch: Arc::new(UreqHttpGet::new()),
        })
    }

    fn validate_credentials(
        &self,
    ) -> std::result::Result<(), ConnectStorageError> {
        let has_access = self.access_token.is_some();
        let has_refresh = self.refresh_token.is_some();
        if !has_access && !has_refresh {
            return Err(ConnectStorageError::NotAuthenticated {
                kind: "onedrive",
            });
        }
        let buffer_secs = self
            .token_expiry_buffer_secs
            .unwrap_or(DEFAULT_TOKEN_EXPIRY_BUFFER_SECS);
        if has_access && !has_refresh {
            let token = self.access_token.as_deref().ok_or_else(
                || -> ConnectStorageError {
                    ConnectError::InvalidConfig {
                        message: "access_token required",
                    }
                    .into()
                },
            )?;
            if let Some(exp) = jwt_expires_at(token) {
                let now = SystemTime::now();
                let buffer = Duration::from_secs(buffer_secs);
                if exp <= now + buffer {
                    return Err(ConnectError::InvalidConfig {
                        message: "access_token is expired and no refresh_token provided",
                    }
                    .into());
                }
            }
        }
        Ok(())
    }
}

#[typetag::serde(name = "onedrive")]
impl StorageConfig for OneDriveConfig {
    fn create_connector(
        &self,
        _identity: String,
    ) -> std::result::Result<Arc<dyn StorageConnector>, AuthorizationError>
    {
        Ok(Arc::new(OneDriveConnector::new(self.clone())))
    }

    fn start_authorization(
        self: Box<Self>,
    ) -> std::result::Result<Box<dyn StartedAuthorization>, AuthStorageError>
    {
        OneDriveAuthorization::start(*self).map(|authorization| {
            Box::new(authorization) as Box<dyn StartedAuthorization>
        })
    }
}

struct OneDriveConnector {
    config: OneDriveConfig,
    storage: Mutex<Option<OneDriveStorage>>,
}

impl OneDriveConnector {
    fn new(config: OneDriveConfig) -> Self {
        Self {
            config,
            storage: Mutex::new(None),
        }
    }

    fn open(
        &self,
    ) -> std::result::Result<OneDriveStorage, ConnectStorageError> {
        let mut storage = self.storage.lock();
        if let Some(storage) = storage.as_ref() {
            self.config.validate_credentials()?;
            return Ok(storage.clone());
        }
        Ok(storage.insert(self.config.clone().connect()?).clone())
    }
}

#[async_trait::async_trait(?Send)]
impl StorageConnector for OneDriveConnector {
    async fn connect(
        &self,
    ) -> std::result::Result<Box<dyn Storage>, ConnectStorageError> {
        Ok(Box::new(self.open()?))
    }
}

pub struct OneDriveStorage<T = OneDriveTokenSource, F = UreqHttpGet>
where
    T: BearerToken,
    F: HttpGet,
{
    root: PathBuf,
    endpoint: String,
    token: std::sync::Arc<T>,
    fetch: std::sync::Arc<F>,
}

impl<T, F> OneDriveStorage<T, F>
where
    T: BearerToken,
    F: HttpGet,
{
    fn path_to_graph_segment(path: &Path) -> String {
        if path.as_os_str().is_empty() {
            return "".to_string();
        }
        let has_normal =
            path.components().any(|c| matches!(c, Component::Normal(_)));
        if !has_normal {
            return "".to_string();
        }
        let s = path.to_string_lossy();
        let s = s.trim_start_matches('/').replace('\\', "/");
        let s = s.trim_end_matches('/');
        if s.is_empty() || s == "." {
            return "".to_string();
        }
        format!("/{}", urlencoding::encode(s).into_owned())
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphDriveItem {
    name: String,
    size: Option<u64>,
    #[serde(default)]
    folder: Option<serde_json::Value>,
    last_modified_date_time: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GraphChildrenResponse {
    value: Vec<GraphDriveItem>,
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

impl<T, F> OneDriveStorage<T, F>
where
    T: BearerToken,
    F: HttpGet,
{
    fn read_dir(
        &self,
        path: StoragePath,
    ) -> std::result::Result<
        Box<dyn Iterator<Item = Box<dyn DirEntry>>>,
        ReadDirError,
    > {
        let token =
            self.token.access_token().map_err(read_dir_backend_error)?;
        let full_path = if path.as_path().as_os_str().is_empty() {
            self.root.clone()
        } else {
            self.root.join(path.as_path())
        };
        let segment = Self::path_to_graph_segment(&full_path);
        let url = if segment.is_empty() {
            format!("{}/me/drive/root/children", self.endpoint)
        } else {
            format!("{}/me/drive/root:{}:/children", self.endpoint, segment)
        };
        let auth = format!("Bearer {}", token);
        let headers = [("Authorization", auth.as_str())];
        let (status, body) = self
            .fetch
            .get(&url, &headers)
            .map_err(read_dir_backend_error)?;
        if status != 200 {
            return Err(read_dir_status_error(status, &body));
        }
        let parsed: GraphChildrenResponse = serde_json::from_slice(&body)
            .map_err(|source| ReadDirError::Unknown {
                message: Error::ListResponse {
                    url: url.clone(),
                    source,
                }
                .to_string(),
            })?;
        let entries: Vec<Box<dyn DirEntry>> = parsed
            .value
            .into_iter()
            .map(|item| {
                let is_dir = item.folder.is_some();
                let size = item.size.unwrap_or(0);
                let accessed = item
                    .last_modified_date_time
                    .as_deref()
                    .map(parse_last_modified)
                    .unwrap_or(UNIX_EPOCH);
                Box::new(OneDriveDirEntry {
                    file_name: item.name,
                    is_dir,
                    size,
                    accessed,
                }) as Box<dyn DirEntry>
            })
            .collect();
        Ok(Box::new(entries.into_iter()))
    }

    fn read_range(
        &self,
        path: StoragePath,
        range: std::ops::Range<u64>,
    ) -> std::result::Result<Vec<u8>, ReadFileAtError> {
        let token = self
            .token
            .access_token()
            .map_err(read_file_at_backend_error)?;
        let full_path = self.root.join(path.as_path());
        let segment = Self::path_to_graph_segment(&full_path);
        let url =
            format!("{}/me/drive/root:{}:/content", self.endpoint, segment);
        let range_header =
            format!("bytes={}-{}", range.start, range.end.saturating_sub(1));
        let auth = format!("Bearer {}", token);
        let headers = [
            ("Authorization", auth.as_str()),
            ("Range", range_header.as_str()),
        ];
        let (status, mut body) = self
            .fetch
            .get(&url, &headers)
            .map_err(read_file_at_backend_error)?;
        if status != 200 && status != 206 {
            return Err(read_file_at_status_error(status, &body));
        }
        if status == 200 && range.start != 0 {
            return Err(ReadFileAtError::Unknown {
                message: "server ignored the range request".into(),
            });
        }
        let length = (range.end - range.start).min(body.len() as u64) as usize;
        body.truncate(length);
        Ok(body)
    }
}

fn parse_last_modified(s: &str) -> SystemTime {
    DateTime::parse_from_rfc3339(s.trim())
        .map(|dt| dt.with_timezone(&Utc).into())
        .unwrap_or(UNIX_EPOCH)
}

impl<T: BearerToken, F: HttpGet> Clone for OneDriveStorage<T, F> {
    fn clone(&self) -> Self {
        Self {
            root: self.root.clone(),
            endpoint: self.endpoint.clone(),
            token: self.token.clone(),
            fetch: self.fetch.clone(),
        }
    }
}
#[async_trait::async_trait(?Send)]
impl<T: BearerToken, F: HttpGet> Storage for OneDriveStorage<T, F> {
    async fn read_dir(
        &self,
        path: StoragePath,
    ) -> std::result::Result<crate::domain::DirStream, ReadDirError> {
        let storage = self.clone();
        tokio::task::spawn_blocking(move || {
            storage
                .read_dir(path)
                .map(|entries| entries.collect::<Vec<_>>())
        })
        .await
        .map_err(|e| ReadDirError::Unknown {
            message: e.to_string(),
        })?
        .map(|entries| {
            Box::pin(futures::stream::iter(entries.into_iter().map(Ok)))
                as crate::domain::DirStream
        })
    }
    async fn read_file_at(
        &self,
        path: StoragePath,
        writer: &mut (dyn AsyncWrite + Unpin),
        range: std::ops::Range<u64>,
    ) -> std::result::Result<u64, ReadFileAtError> {
        if range.start > range.end {
            return Err(ReadFileAtError::Unknown {
                message: "invalid range".into(),
            });
        }
        let mut offset = range.start;
        while offset < range.end {
            let end = offset
                + (range.end - offset)
                    .min(crate::domain::MAX_READ_FILE_AT_RANGE_SIZE as u64);
            let path = path.clone();
            let storage = self.clone();
            let bytes = tokio::task::spawn_blocking(move || {
                match storage.read_range(path, offset..end) {
                    Err(ReadFileAtError::RangeNotSatisfiable) => Ok(Vec::new()),
                    result => result,
                }
            })
            .await
            .map_err(|e| ReadFileAtError::Unknown {
                message: e.to_string(),
            })??;
            if bytes.is_empty() {
                break;
            }
            writer
                .write_all(&bytes)
                .await
                .map_err(ReadFileAtError::Write)?;
            offset += bytes.len() as u64;
        }
        Ok(offset - range.start)
    }
}

#[cfg(test)]
mod tests;

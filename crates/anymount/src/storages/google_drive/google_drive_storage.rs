mod google_drive_write_session;

use self::google_drive_write_session::GoogleDriveWriteSession;
use crate::domain::{
    AuthorizationError, DirEntry, DirStream, MAX_READ_FILE_AT_RANGE_SIZE,
    ReadDirError, ReadFileAtError, StartWriteFileError, Storage, StoragePath,
    WriteFileSession,
};
use crate::oauth_runtime::{DownloadBody, OAuthRuntime};
use futures::{
    Stream, StreamExt, TryStreamExt,
    io::{AsyncWrite, AsyncWriteExt},
    stream,
};
use oauth2::http::{HeaderValue, Method, Request, header};
use serde::Deserialize;
use std::{
    borrow::Cow,
    collections::HashSet,
    fmt,
    ops::Range,
    path::Path,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};
use url::Url;

const FILES_URL: &str = "https://www.googleapis.com/drive/v3/files";
const UPLOADS_URL: &str = "https://www.googleapis.com/upload/drive/v3/files";
const FOLDER_MIME: &str = "application/vnd.google-apps.folder";

type CreatePath = (String, String);

#[derive(Clone, Default)]
pub struct PendingCreates(Arc<Mutex<HashSet<Arc<CreatePath>>>>);

/// Lists, reads, and writes files in a Google Drive folder.
#[derive(Clone)]
pub struct GoogleDriveStorage {
    root_id: String,
    authorization: HeaderValue,
    http: OAuthRuntime,
    files: Url,
    uploads: Url,
    pending_creates: PendingCreates,
}

impl fmt::Debug for GoogleDriveStorage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleDriveStorage").finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DriveFile {
    id: String,
    name: String,
    mime_type: String,
    size: Option<String>,
    viewed_by_me_time: Option<String>,
}

impl DriveFile {
    fn is_folder(&self) -> bool {
        self.mime_type == FOLDER_MIME
    }

    fn is_workspace(&self) -> bool {
        self.mime_type.starts_with("application/vnd.google-apps.")
    }
}

impl DirEntry for DriveFile {
    fn file_name(&self) -> String {
        self.name.clone()
    }

    fn is_dir(&self) -> bool {
        self.is_folder()
    }

    fn size(&self) -> Option<u64> {
        self.size
            .as_deref()
            .and_then(|size| size.parse().ok())
            .or_else(|| self.is_workspace().then_some(0))
    }

    fn accessed(&self) -> Option<SystemTime> {
        Some(
            self.viewed_by_me_time
                .as_deref()
                .and_then(|time| {
                    chrono::DateTime::parse_from_rfc3339(time).ok()
                })
                .map_or(UNIX_EPOCH, SystemTime::from),
        )
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FilePage {
    #[serde(default)]
    files: Vec<DriveFile>,
    next_page_token: Option<String>,
    #[serde(default)]
    incomplete_search: bool,
}

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error("Google Drive returned HTTP {0}")]
    Status(u16),
    #[error("Google Drive request could not be completed")]
    Unavailable,
    #[error("{0}")]
    Invalid(&'static str),
    #[error("Google Drive path not found")]
    Missing,
    #[error("multiple Google Drive entries have the same name")]
    Ambiguous,
    #[error("Google Drive path is not a directory")]
    NotDirectory,
}

fn quote_query(value: &str) -> String {
    value.replace('\\', "\\\\").replace('\'', "\\'")
}

fn is_addressable(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
        && !name.contains(['/', '\\', '<', '>', ':', '"', '|', '?', '*'])
        && !name.chars().any(char::is_control)
}

pub fn with_runtime(
    root_id: String,
    authorization: HeaderValue,
    http: OAuthRuntime,
    pending_creates: PendingCreates,
) -> GoogleDriveStorage {
    GoogleDriveStorage {
        root_id,
        authorization,
        http,
        files: Url::parse(FILES_URL).expect("fixed Drive files URL"),
        uploads: Url::parse(UPLOADS_URL).expect("fixed Drive uploads URL"),
        pending_creates,
    }
}

fn file_url(collection: &Url, id: &str) -> Url {
    let mut url = collection.clone();
    url.path_segments_mut()
        .expect("fixed Drive URL supports paths")
        .push(id);
    url
}

impl GoogleDriveStorage {
    #[cfg(test)]
    pub fn with_test_runtime(http: OAuthRuntime) -> Self {
        with_runtime(
            "root".into(),
            HeaderValue::from_static("Bearer fixture"),
            http,
            PendingCreates::default(),
        )
    }

    fn request(
        &self,
        method: Method,
        url: Url,
    ) -> oauth2::http::request::Builder {
        Request::builder()
            .method(method)
            .uri(url.as_str())
            .header(header::AUTHORIZATION, self.authorization.clone())
    }

    async fn page(&self, url: Url) -> Result<FilePage, Failure> {
        let request = self
            .request(Method::GET, url)
            .body(Vec::new())
            .map_err(|_| Failure::Invalid("invalid Drive listing request"))?;
        let response = self
            .http
            .request(request)
            .await
            .map_err(|_| Failure::Unavailable)?;
        if !response.status().is_success() {
            return Err(Failure::Status(response.status().as_u16()));
        }
        let page: FilePage = serde_json::from_slice(response.body())
            .map_err(|_| Failure::Invalid("invalid Drive listing response"))?;
        if page.incomplete_search {
            return Err(Failure::Invalid(
                "Google Drive returned an incomplete listing",
            ));
        }
        if page
            .files
            .iter()
            .any(|file| matches!(file.id.as_str(), "" | "." | ".."))
        {
            return Err(Failure::Invalid("invalid Drive file ID"));
        }
        Ok(page)
    }

    fn pages(
        &self,
        parent: &str,
        name: Option<&str>,
    ) -> impl Stream<Item = Result<Vec<DriveFile>, Failure>> + use<> {
        let mut query =
            format!("'{}' in parents and trashed = false", quote_query(parent));
        if let Some(name) = name {
            query.push_str(&format!(" and name = '{}'", quote_query(name)));
        }
        let mut url = self.files.clone();
        url.query_pairs_mut()
            .append_pair("q", &query)
            .append_pair("fields", "nextPageToken,incompleteSearch,files(id,name,mimeType,size,viewedByMeTime)")
            .append_pair("pageSize", "100");
        stream::try_unfold(
            (self.clone(), url, Some(String::new()), HashSet::new()),
            |(storage, url, token, mut seen)| async move {
                let Some(token) = token else {
                    return Ok(None);
                };
                let mut request_url = url.clone();
                if !token.is_empty() {
                    request_url
                        .query_pairs_mut()
                        .append_pair("pageToken", &token);
                }
                let page = storage.page(request_url).await?;
                if let Some(next) = &page.next_page_token
                    && (next.is_empty() || !seen.insert(next.clone()))
                {
                    return Err(Failure::Invalid(
                        "invalid Drive pagination token",
                    ));
                }
                Ok(Some((
                    page.files,
                    (storage, url, page.next_page_token, seen),
                )))
            },
        )
    }

    async fn find_child(
        &self,
        parent: &str,
        name: &str,
    ) -> Result<Option<DriveFile>, Failure> {
        if !is_addressable(name) {
            return Err(Failure::Invalid("invalid Drive path component"));
        }
        let pages = self.pages(parent, Some(name));
        futures::pin_mut!(pages);
        let mut found = None;
        while let Some(files) = pages.try_next().await? {
            for file in files.into_iter().filter(|file| file.name == name) {
                if found.is_some() {
                    return Err(Failure::Ambiguous);
                }
                found = Some(file);
            }
        }
        Ok(found)
    }

    async fn resolve(&self, path: &Path) -> Result<Option<DriveFile>, Failure> {
        let mut found: Option<DriveFile> = None;
        for component in path.iter() {
            let parent = match &found {
                None => self.root_id.as_str(),
                Some(file) if file.is_folder() => &file.id,
                Some(_) => return Err(Failure::NotDirectory),
            };
            let name = component
                .to_str()
                .ok_or(Failure::Invalid("Drive path is not UTF-8"))?;
            found = Some(
                self.find_child(parent, name)
                    .await?
                    .ok_or(Failure::Missing)?,
            );
        }
        Ok(found)
    }

    async fn folder_id(&self, path: &Path) -> Result<Cow<'_, str>, Failure> {
        match self.resolve(path).await? {
            None => Ok(Cow::Borrowed(&self.root_id)),
            Some(file) if file.is_folder() => Ok(Cow::Owned(file.id)),
            Some(_) => Err(Failure::NotDirectory),
        }
    }
}

fn dir_error(error: Failure) -> ReadDirError {
    match error {
        Failure::Missing | Failure::Status(404) => ReadDirError::NotFound,
        Failure::NotDirectory => ReadDirError::NotADirectory,
        Failure::Status(401) => AuthorizationError::SignInRequired.into(),
        Failure::Status(403) => ReadDirError::PermissionDenied,
        Failure::Unavailable | Failure::Status(429 | 500..=599) => {
            ReadDirError::Unavailable {
                message: error.to_string(),
            }
        }
        _ => ReadDirError::Unknown {
            message: error.to_string(),
        },
    }
}

fn file_error(error: Failure) -> ReadFileAtError {
    match error {
        Failure::Missing | Failure::Status(404) => ReadFileAtError::NotFound,
        Failure::NotDirectory => ReadFileAtError::NotAFile,
        Failure::Status(401) => AuthorizationError::SignInRequired.into(),
        Failure::Status(403) => ReadFileAtError::PermissionDenied,
        Failure::Unavailable | Failure::Status(429 | 500..=599) => {
            ReadFileAtError::Unavailable {
                message: error.to_string(),
            }
        }
        _ => ReadFileAtError::Unknown {
            message: error.to_string(),
        },
    }
}

fn invalid_content_range() -> ReadFileAtError {
    ReadFileAtError::Unknown {
        message: "missing or invalid Google Drive Content-Range".into(),
    }
}

fn partial_range(
    value: &str,
    start: u64,
    end: u64,
) -> Option<(usize, Option<u64>)> {
    let (interval, total) = value.strip_prefix("bytes ")?.split_once('/')?;
    let (first, last) = interval.split_once('-')?;
    let first = first.parse::<u64>().ok()?;
    let last = last.parse::<u64>().ok()?;
    let total = if total == "*" {
        None
    } else {
        Some(total.parse::<u64>().ok()?)
    };
    if first != start
        || last < first
        || last >= end
        || total.is_some_and(|total| total <= last)
    {
        return None;
    }
    Some(((last - first + 1) as usize, total))
}

async fn read_bounded(
    mut body: DownloadBody,
    limit: usize,
) -> Result<Vec<u8>, ReadFileAtError> {
    fn oversized() -> ReadFileAtError {
        ReadFileAtError::Unknown {
            message: "Google Drive returned too many bytes".into(),
        }
    }

    let mut bytes = body
        .try_next()
        .await
        .map_err(|_| file_error(Failure::Unavailable))?
        .unwrap_or_default();
    if bytes.len() > limit {
        return Err(oversized());
    }
    while let Some(chunk) = body
        .try_next()
        .await
        .map_err(|_| file_error(Failure::Unavailable))?
    {
        if chunk.len() > limit - bytes.len() {
            return Err(oversized());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[async_trait::async_trait(?Send)]
impl Storage for GoogleDriveStorage {
    async fn read_dir(
        &self,
        path: StoragePath,
    ) -> Result<DirStream, ReadDirError> {
        let parent = self.folder_id(path.as_path()).await.map_err(dir_error)?;
        let mut pages = Box::pin(self.pages(&parent, None));
        let first = pages
            .try_next()
            .await
            .map_err(dir_error)?
            .expect("listing requests a first page");
        let entries = stream::iter([Ok(first)])
            .chain(pages)
            .map_err(dir_error)
            .map_ok(|files| {
                stream::iter(
                    files
                        .into_iter()
                        .filter(|file| is_addressable(&file.name))
                        .map(|file| Ok(Box::new(file) as Box<dyn DirEntry>)),
                )
            })
            .try_flatten();
        Ok(Box::pin(entries))
    }

    async fn read_file_at(
        &self,
        path: StoragePath,
        writer: &mut (dyn AsyncWrite + Unpin),
        range: Range<u64>,
    ) -> Result<u64, ReadFileAtError> {
        if range.start > range.end {
            return Err(ReadFileAtError::RangeNotSatisfiable);
        }
        if range.is_empty() {
            return Ok(0);
        }
        let file = self
            .resolve(path.as_path())
            .await
            .map_err(file_error)?
            .ok_or(ReadFileAtError::NotAFile)?;
        if file.is_folder() {
            return Err(ReadFileAtError::NotAFile);
        }
        if file.is_workspace() {
            return Err(ReadFileAtError::NotSupported);
        }
        let mut url = file_url(&self.files, &file.id);
        url.query_pairs_mut().append_pair("alt", "media");
        let mut offset = range.start;
        while offset < range.end {
            let end = offset
                + (range.end - offset).min(MAX_READ_FILE_AT_RANGE_SIZE as u64);
            let request = self
                .request(Method::GET, url.clone())
                .header(header::RANGE, format!("bytes={offset}-{}", end - 1))
                .body(Vec::new())
                .map_err(|_| {
                    file_error(Failure::Invalid("invalid Drive range request"))
                })?;
            let response = self
                .http
                .download(request)
                .await
                .map_err(|_| file_error(Failure::Unavailable))?;
            let status = response.status().as_u16();
            let content_range = response.headers().get(header::CONTENT_RANGE);
            let (limit, total) = match status {
                206 => content_range
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| partial_range(value, offset, end))
                    .ok_or_else(invalid_content_range)?,
                200 if offset == 0 => (end as usize, None),
                200 => {
                    return Err(file_error(Failure::Invalid(
                        "Google Drive ignored the range request",
                    )));
                }
                416 => {
                    if let Some(value) = content_range
                        && !value
                            .to_str()
                            .ok()
                            .and_then(|value| value.strip_prefix("bytes */"))
                            .and_then(|total| total.parse().ok())
                            .is_some_and(|total| offset >= total)
                    {
                        return Err(ReadFileAtError::RangeNotSatisfiable);
                    }
                    break;
                }
                _ => return Err(file_error(Failure::Status(status))),
            };
            let bytes = read_bounded(response.into_body(), limit).await?;
            if status == 206 && bytes.len() != limit {
                return Err(invalid_content_range());
            }
            writer
                .write_all(&bytes)
                .await
                .map_err(ReadFileAtError::Write)?;
            offset += bytes.len() as u64;
            if status == 200 || total == Some(offset) {
                break;
            }
        }
        Ok(offset - range.start)
    }

    async fn start_write_file(
        &self,
        path: StoragePath,
    ) -> Result<Box<dyn WriteFileSession + '_>, StartWriteFileError> {
        GoogleDriveWriteSession::start(self, path).await
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::{FOLDER_MIME, GoogleDriveStorage};
    use crate::domain::{
        ReadDirError, ReadFileAtError, StartWriteFileError, Storage,
        StoragePath, WriteFileError,
    };
    use crate::test_utils::mocks::{FakeOAuthRuntime, RecordedRequest};
    use futures::{FutureExt, StreamExt, io::AsyncWriteExt};
    use oauth2::http::Response;
    use serde_json::json;

    fn storage() -> (GoogleDriveStorage, FakeOAuthRuntime) {
        let http = FakeOAuthRuntime::new(0);
        (http.google_drive(), http)
    }

    fn path(name: &str) -> StoragePath {
        StoragePath::try_from(std::path::PathBuf::from(name))
            .expect("storage path")
    }

    fn header<'a>(request: &'a RecordedRequest, name: &str) -> Option<&'a str> {
        request
            .headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    #[tokio::test]
    async fn listing_uses_parent_ids_and_reports_pagination_errors() {
        let (storage, http) = storage();
        http.push_json(200, json!({"files":[{"id":"folder-id","name":"a'b","mimeType":FOLDER_MIME}]}));
        http.push_json(200, json!({"nextPageToken":"next","files":[
            {"id":"file","name":"report","mimeType":"text/plain","size":"7","viewedByMeTime":"1970-01-01T00:00:01Z"},
            {"id":"bad","name":"../escape","mimeType":"text/plain"}
        ]}));
        http.push_json(200, json!({"nextPageToken":"next"}));
        let mut entries = storage.read_dir(path("a'b")).await.expect("listing");
        let entry = entries.next().await.expect("entry").expect("metadata");
        assert_eq!(entry.file_name(), "report");
        assert_eq!(entry.size(), Some(7));
        assert_eq!(
            entry.accessed(),
            Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1))
        );
        assert!(matches!(
            entries.next().await,
            Some(Err(ReadDirError::Unknown { .. }))
        ));
        assert!(entries.next().await.is_none());
        let requests = http.requests();
        assert_eq!(requests.len(), 3);
        assert_eq!(
            header(&requests[0], "authorization"),
            Some("Bearer fixture")
        );
        let query = url::Url::parse(&requests[0].url).expect("URL");
        assert!(query.query_pairs().any(|(key, value)| key == "q"
            && value
                == "'root' in parents and trashed = false and name = 'a\\'b'"));
        let query = url::Url::parse(&requests[2].url).expect("URL");
        assert!(query.query_pairs().any(|(key, value)| key == "q"
            && value == "'folder-id' in parents and trashed = false"));
        assert!(
            query
                .query_pairs()
                .any(|(key, value)| key == "pageToken" && value == "next")
        );

        http.push_json(200, json!({"incompleteSearch":true}));
        assert!(matches!(
            storage.read_dir(StoragePath::root()).await,
            Err(ReadDirError::Unknown { .. })
        ));
        http.push_json(403, json!({}));
        assert!(matches!(
            storage.read_dir(StoragePath::root()).await,
            Err(ReadDirError::PermissionDenied)
        ));
    }

    #[tokio::test]
    async fn rejects_ambiguous_names_across_pages_and_workspace_content() {
        let (storage, http) = storage();
        http.push_json(200, json!({"nextPageToken":"next","files":[{"id":"one","name":"a","mimeType":"text/plain"}]}));
        http.push_json(
            200,
            json!({"files":[{"id":"two","name":"a","mimeType":"text/plain"}]}),
        );
        let mut sink = Vec::new();
        assert!(matches!(
            storage.read_file_at(path("a"), &mut sink, 0..1).await,
            Err(ReadFileAtError::Unknown { message }) if message.contains("same name")
        ));
        let document = json!({"files":[{"id":"doc","name":"a","mimeType":"application/vnd.google-apps.document"}]});
        http.push_json(200, document.clone());
        assert!(matches!(
            storage.read_file_at(path("a"), &mut sink, 0..1).await,
            Err(ReadFileAtError::NotSupported)
        ));
        http.push_json(200, document);
        assert!(matches!(
            storage.start_write_file(path("a")).await,
            Err(StartWriteFileError::NotSupported)
        ));
        assert!(sink.is_empty());
    }

    #[tokio::test]
    async fn reads_bounded_ranges_sequentially_and_validates_before_writing() {
        let (storage, http) = storage();
        let file = json!({"files":[{"id":"file-id","name":"a","mimeType":"text/plain"}]});
        http.push_json(200, file.clone());
        http.push_response(
            Response::builder()
                .status(206)
                .header("Content-Range", "bytes 1-65536/65539")
                .body(vec![b'a'; 65536])
                .expect("first range"),
        );
        http.push_response(
            Response::builder()
                .status(206)
                .header("Content-Range", "bytes 65537-65538/65539")
                .body(b"bc".to_vec())
                .expect("EOF range"),
        );
        let mut sink = b"prefix".to_vec();
        assert_eq!(
            storage
                .read_file_at(path("a"), &mut sink, 1..65540)
                .await
                .expect("short EOF"),
            65538
        );
        assert_eq!(&sink[..6], b"prefix");
        assert_eq!(&sink[65542..], b"bc");

        http.push_json(200, file.clone());
        http.push_response(
            Response::builder()
                .status(206)
                .header("Content-Range", "bytes 0-1/65539")
                .body(b"bc".to_vec())
                .expect("wrong offset"),
        );
        assert!(matches!(
            storage.read_file_at(path("a"), &mut sink, 1..3).await,
            Err(ReadFileAtError::Unknown { .. })
        ));
        http.push_json(200, file);
        http.push_body(200, b"too long".to_vec());
        assert!(matches!(
            storage.read_file_at(path("a"), &mut sink, 0..2).await,
            Err(ReadFileAtError::Unknown { .. })
        ));
        assert_eq!(sink.len(), 65544);
        let requests = http.requests();
        assert!(requests[1].url.ends_with("/files/file-id?alt=media"));
        assert_eq!(header(&requests[1], "range"), Some("bytes=1-65536"));
        assert_eq!(header(&requests[2], "range"), Some("bytes=65537-65539"));
    }

    #[tokio::test]
    async fn creates_and_replaces_only_on_finish() {
        let (storage, http) = storage();
        http.push_json(200, json!({"files":[]}));
        let mut session = storage
            .start_write_file(path("report.txt"))
            .await
            .expect("new file");
        let body = b"\r\n--anymount-gdrive-boundary-00000000\r\nfirst content";
        session.write_all(body).await.expect("stage");
        session.flush().await.expect("flush");
        session.close().await.expect("close");
        assert_eq!(http.requests().len(), 1);
        http.push_json(200, json!({"files":[]}));
        let response = http.defer_response();
        assert!(session.finish().now_or_never().is_none());
        assert!(session.abort().await.is_err());

        let other_handle = storage.clone();
        http.push_json(200, json!({"files":[]}));
        assert!(matches!(
            other_handle.start_write_file(path("report.txt")).await,
            Err(StartWriteFileError::Failed { message })
                if message.contains("already creating")
        ));
        response
            .send(Response::new(Vec::new()))
            .expect("server response");
        session.finish().await.expect("resume finish");
        session.finish().await.expect("repeat finish");
        let requests = http.requests();
        assert_eq!(requests.len(), 4);
        let upload = &requests[2];
        assert_eq!(upload.method, "POST");
        assert!(
            upload
                .url
                .ends_with("/upload/drive/v3/files?uploadType=multipart")
        );
        let content_type =
            header(upload, "content-type").expect("content type");
        assert!(content_type.starts_with("multipart/related; boundary="));
        assert!(!content_type.ends_with("-00000000"));
        assert!(upload.body.windows(body.len()).any(|part| part == body));
        let multipart =
            std::str::from_utf8(&upload.body).expect("fixture upload");
        assert!(
            multipart.contains(r#"{"name":"report.txt","parents":["root"]}"#)
        );

        http.push_json(200, json!({"files":[{"id":"file-id","name":"report.txt","mimeType":"text/plain"}]}));
        http.push_body(200, Vec::new());
        let mut session = storage
            .start_write_file(path("report.txt"))
            .await
            .expect("replace");
        session.write_all(b"replacement").await.expect("stage");
        session.finish().await.expect("finish");
        let requests = http.requests();
        assert_eq!(requests[5].method, "PATCH");
        assert!(
            requests[5]
                .url
                .ends_with("/upload/drive/v3/files/file-id?uploadType=media")
        );
        assert_eq!(requests[5].body, b"replacement");
    }

    #[tokio::test]
    async fn create_fails_if_the_name_appears_while_staging() {
        let (storage, http) = storage();
        http.push_json(200, json!({"files":[]}));
        let mut session = storage
            .start_write_file(path("report.txt"))
            .await
            .expect("start");
        session.write_all(b"staged").await.expect("write");

        http.push_json(200, json!({"files":[{"id":"other","name":"report.txt","mimeType":"text/plain"}]}));
        assert!(matches!(
            session.finish().await,
            Err(WriteFileError::Failed { message }) if message.contains("now exists")
        ));

        http.push_json(200, json!({"files":[]}));
        let mut next = storage
            .start_write_file(path("report.txt"))
            .await
            .expect("reservation released");
        next.abort().await.expect("abort");
        assert!(
            http.requests()
                .iter()
                .all(|request| request.method == "GET")
        );
    }

    #[tokio::test]
    async fn does_not_upload_aborted_or_oversized_writes() {
        let (storage, http) = storage();
        for _ in 0..2 {
            http.push_json(200, json!({}));
        }
        let mut session =
            storage.start_write_file(path("a")).await.expect("start");
        session.write_all(b"discard").await.expect("stage");
        session.abort().await.expect("abort");
        assert!(session.finish().await.is_err());

        let mut session =
            storage.start_write_file(path("a")).await.expect("start");
        session
            .write_all(&vec![0; 5_000_000])
            .await
            .expect("accept exactly 5 MB");
        assert!(session.write_all(b"x").await.is_err());
        assert!(matches!(
            session.finish().await,
            Err(WriteFileError::Failed { .. })
        ));
        assert_eq!(http.requests().len(), 2);
    }
}

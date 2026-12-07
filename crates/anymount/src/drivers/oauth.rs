//! Async HTTP, timers, and detached work for portable OAuth providers.

use crate::domain::AuthorizationError;
use oauth2::{HttpRequest, HttpResponse};
use std::{future::Future, pin::Pin, sync::Arc, time::Duration};

pub const SAVED_MOUNT_REQUIRES_OWNERSHIP: bool = !cfg!(target_arch = "wasm32");

// A stalled token exchange must release all callers sharing that renewal.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

#[cfg(not(target_arch = "wasm32"))]
pub type RuntimeFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;
#[cfg(target_arch = "wasm32")]
pub type RuntimeFuture<T> = Pin<Box<dyn Future<Output = T> + 'static>>;

pub type DownloadBody =
    Pin<Box<dyn futures::Stream<Item = Result<Vec<u8>, AuthorizationError>>>>;
pub type DownloadResponse = oauth2::http::Response<DownloadBody>;

#[cfg(not(target_arch = "wasm32"))]
pub trait RuntimeBounds: Send + Sync {}
#[cfg(not(target_arch = "wasm32"))]
impl<T: Send + Sync> RuntimeBounds for T {}

/// Allows browser runtime state to own thread-local handles.
#[cfg(target_arch = "wasm32")]
pub trait RuntimeBounds {}
#[cfg(target_arch = "wasm32")]
impl<T> RuntimeBounds for T {}

/// Supplies protocol-boundary I/O and time; implementations never log requests.
pub trait OAuthRuntimePort: RuntimeBounds {
    fn request(
        &self,
        request: HttpRequest,
    ) -> RuntimeFuture<Result<HttpResponse, AuthorizationError>>;
    fn download(
        &self,
        request: HttpRequest,
    ) -> RuntimeFuture<Result<DownloadResponse, AuthorizationError>> {
        let response = self.request(request);
        Box::pin(async move {
            let (parts, body) = response.await?.into_parts();
            let stream: DownloadBody =
                Box::pin(futures::stream::once(async move { Ok(body) }));
            Ok(oauth2::http::Response::from_parts(parts, stream))
        })
    }
    fn sleep(&self, duration: Duration) -> RuntimeFuture<()>;
    fn spawn(&self, future: RuntimeFuture<()>);
    fn now(&self) -> u64;
}

#[derive(Clone)]
pub struct OAuthRuntime(Arc<dyn OAuthRuntimePort>);

impl std::fmt::Debug for OAuthRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OAuthRuntime")
    }
}

impl OAuthRuntime {
    /// Uses the platform's HTTP client, clock, and executor.
    ///
    /// # Errors
    ///
    /// Returns a setup error if the native TLS client cannot initialize.
    pub fn new() -> Result<Self, AuthorizationError> {
        Ok(Self::with_port(PlatformRuntime::new()?))
    }
    pub fn with_port(port: impl OAuthRuntimePort + 'static) -> Self {
        Self(Arc::new(port))
    }
    pub fn request(
        &self,
        request: HttpRequest,
    ) -> RuntimeFuture<Result<HttpResponse, AuthorizationError>> {
        self.0.request(request)
    }
    pub fn download(
        &self,
        request: HttpRequest,
    ) -> RuntimeFuture<Result<DownloadResponse, AuthorizationError>> {
        self.0.download(request)
    }
    pub fn sleep(&self, duration: Duration) -> RuntimeFuture<()> {
        self.0.sleep(duration)
    }
    pub fn spawn(&self, future: RuntimeFuture<()>) {
        self.0.spawn(future);
    }
    pub fn now(&self) -> u64 {
        self.0.now()
    }
}

impl<'a> oauth2::AsyncHttpClient<'a> for OAuthRuntime {
    type Error = AuthorizationError;
    type Future = RuntimeFuture<Result<HttpResponse, AuthorizationError>>;
    fn call(&'a self, request: HttpRequest) -> Self::Future {
        self.request(request)
    }
}

struct PlatformRuntime {
    #[cfg(not(target_arch = "wasm32"))]
    client: reqwest::Client,
}

impl PlatformRuntime {
    fn new() -> Result<Self, AuthorizationError> {
        Ok(Self {
            #[cfg(not(target_arch = "wasm32"))]
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|_| AuthorizationError::Setup)?,
        })
    }
}

impl OAuthRuntimePort for PlatformRuntime {
    fn request(
        &self,
        request: HttpRequest,
    ) -> RuntimeFuture<Result<HttpResponse, AuthorizationError>> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let client = self.client.clone();
            let range = response_limit(&request);
            let prefix_limit = request.extensions().get::<usize>().copied();
            Box::pin(request_with_timeout(
                async move {
                    let (parts, body) = request.into_parts();
                    let mut response = client
                        .request(parts.method, parts.uri.to_string())
                        .headers(parts.headers)
                        .body(body)
                        .send()
                        .await
                        .map_err(|_| AuthorizationError::Temporary)?;
                    let status = response.status().as_u16();
                    let limit = if status == 200 {
                        prefix_limit.or(range)
                    } else {
                        range
                    }
                    .unwrap_or(8 * 1024 * 1024);
                    let mut builder = oauth2::http::Response::builder()
                        .status(response.status());
                    for (name, value) in response.headers() {
                        builder = builder.header(name, value);
                    }
                    let mut body = Vec::new();
                    if range.is_some() && status != 200 && status != 206 {
                        return builder
                            .body(body)
                            .map_err(|_| AuthorizationError::Temporary);
                    }
                    while let Some(chunk) = response
                        .chunk()
                        .await
                        .map_err(|_| AuthorizationError::Temporary)?
                    {
                        let remaining = limit.saturating_sub(body.len());
                        if chunk.len() > remaining {
                            if range.is_some() && status == 200 {
                                body.extend_from_slice(&chunk[..remaining]);
                                break;
                            }
                            return Err(AuthorizationError::Temporary);
                        }
                        body.extend_from_slice(&chunk);
                        if range.is_some()
                            && status == 200
                            && body.len() == limit
                        {
                            break;
                        }
                    }
                    builder
                        .body(body)
                        .map_err(|_| AuthorizationError::Temporary)
                },
                REQUEST_TIMEOUT,
            ))
        }
        #[cfg(target_arch = "wasm32")]
        {
            Box::pin(request_with_timeout(
                browser_request(request),
                REQUEST_TIMEOUT,
            ))
        }
    }
    fn download(
        &self,
        request: HttpRequest,
    ) -> RuntimeFuture<Result<DownloadResponse, AuthorizationError>> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let client = self.client.clone();
            Box::pin(async move {
                let (parts, body) = request.into_parts();
                let response = request_with_timeout(
                    async move {
                        client
                            .request(parts.method, parts.uri.to_string())
                            .headers(parts.headers)
                            .body(body)
                            .send()
                            .await
                            .map_err(|_| AuthorizationError::Temporary)
                    },
                    REQUEST_TIMEOUT,
                )
                .await?;
                let status = response.status();
                let mut builder =
                    oauth2::http::Response::builder().status(status);
                if let Some(range) =
                    response.headers().get(oauth2::http::header::CONTENT_RANGE)
                {
                    builder = builder
                        .header(oauth2::http::header::CONTENT_RANGE, range);
                }
                let stream = futures::stream::unfold(
                    (response, bytes::Bytes::new()),
                    |(mut response, mut pending)| async move {
                        if pending.is_empty() {
                            match request_with_timeout(
                                async {
                                    response.chunk().await.map_err(|_| {
                                        AuthorizationError::Temporary
                                    })
                                },
                                REQUEST_TIMEOUT,
                            )
                            .await
                            {
                                Ok(Some(chunk)) => pending = chunk,
                                Ok(None) => return None,
                                Err(error) => {
                                    return Some((
                                        Err(error),
                                        (response, pending),
                                    ));
                                }
                            }
                        }
                        let length = pending
                            .len()
                            .min(crate::domain::MAX_READ_FILE_AT_RANGE_SIZE);
                        let chunk = pending.split_to(length).to_vec();
                        Some((Ok(chunk), (response, pending)))
                    },
                );
                let body: DownloadBody = Box::pin(stream);
                builder
                    .body(body)
                    .map_err(|_| AuthorizationError::Temporary)
            })
        }
        #[cfg(target_arch = "wasm32")]
        {
            Box::pin(async move {
                let (response, abort) = request_with_timeout(
                    browser_fetch(request),
                    REQUEST_TIMEOUT,
                )
                .await?;
                let mut builder =
                    oauth2::http::Response::builder().status(response.status());
                if let Some(range) = response
                    .headers()
                    .get("Content-Range")
                    .map_err(|_| AuthorizationError::Temporary)?
                {
                    builder = builder
                        .header(oauth2::http::header::CONTENT_RANGE, range);
                }
                let stream = browser_download_body(response, abort)?;
                builder
                    .body(stream)
                    .map_err(|_| AuthorizationError::Temporary)
            })
        }
    }
    fn sleep(&self, duration: Duration) -> RuntimeFuture<()> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            Box::pin(tokio::time::sleep(duration))
        }
        #[cfg(target_arch = "wasm32")]
        {
            Box::pin(gloo_timers::future::TimeoutFuture::new(
                duration.as_millis().min(u128::from(u32::MAX)) as u32,
            ))
        }
    }
    fn spawn(&self, future: RuntimeFuture<()>) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            tokio::spawn(future);
        }
        #[cfg(target_arch = "wasm32")]
        {
            wasm_bindgen_futures::spawn_local(future);
        }
    }
    fn now(&self) -> u64 {
        #[cfg(not(target_arch = "wasm32"))]
        {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
        }
        #[cfg(target_arch = "wasm32")]
        {
            (js_sys::Date::now() / 1000.0) as u64
        }
    }
}

async fn request_with_timeout<T>(
    request: impl Future<Output = Result<T, AuthorizationError>>,
    duration: Duration,
) -> Result<T, AuthorizationError> {
    #[cfg(not(target_arch = "wasm32"))]
    let timer = tokio::time::sleep(duration);
    #[cfg(target_arch = "wasm32")]
    let timer = gloo_timers::future::TimeoutFuture::new(
        duration.as_millis().min(u128::from(u32::MAX)) as u32,
    );
    futures::pin_mut!(request, timer);
    match futures::future::select(request, timer).await {
        futures::future::Either::Left((result, _)) => result,
        futures::future::Either::Right(((), _)) => {
            Err(AuthorizationError::Temporary)
        }
    }
}

// Metadata can be larger than a range; do not buffer a full ignored download.
fn response_limit(request: &HttpRequest) -> Option<usize> {
    request
        .headers()
        .get(oauth2::http::header::RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("bytes="))
        .and_then(|value| value.split_once('-'))
        .and_then(|(start, end)| {
            end.parse::<u64>()
                .ok()?
                .checked_sub(start.parse().ok()?)?
                .checked_add(1)
        })
        .map(|length| {
            length.min(crate::domain::MAX_READ_FILE_AT_RANGE_SIZE as u64)
                as usize
        })
}

#[cfg(target_arch = "wasm32")]
struct FetchAbort(js_sys::Object);

#[cfg(target_arch = "wasm32")]
impl FetchAbort {
    fn new(options: &web_sys::RequestInit) -> Result<Self, AuthorizationError> {
        use wasm_bindgen::{JsCast, JsValue};
        let constructor = js_sys::Reflect::get(
            &js_sys::global(),
            &JsValue::from_str("AbortController"),
        )
        .map_err(|_| AuthorizationError::Setup)?
        .dyn_into::<js_sys::Function>()
        .map_err(|_| AuthorizationError::Setup)?;
        let controller =
            js_sys::Reflect::construct(&constructor, &js_sys::Array::new())
                .map_err(|_| AuthorizationError::Setup)?;
        let signal =
            js_sys::Reflect::get(&controller, &JsValue::from_str("signal"))
                .map_err(|_| AuthorizationError::Setup)?;
        if !js_sys::Reflect::set(
            options.as_ref(),
            &JsValue::from_str("signal"),
            &signal,
        )
        .map_err(|_| AuthorizationError::Setup)?
        {
            return Err(AuthorizationError::Setup);
        }
        Ok(Self(controller.into()))
    }
}

#[cfg(target_arch = "wasm32")]
impl Drop for FetchAbort {
    fn drop(&mut self) {
        use wasm_bindgen::{JsCast, JsValue};
        if let Ok(abort) =
            js_sys::Reflect::get(&self.0, &JsValue::from_str("abort"))
        {
            if let Some(abort) = abort.dyn_ref::<js_sys::Function>() {
                let _ = abort.call0(&self.0);
            }
        }
    }
}
#[cfg(target_arch = "wasm32")]
async fn browser_request(
    request: HttpRequest,
) -> Result<HttpResponse, AuthorizationError> {
    let range = response_limit(&request);
    let prefix_limit = request.extensions().get::<usize>().copied();
    let (response, _abort) = browser_fetch(request).await?;
    browser_response(response, range, prefix_limit).await
}

#[cfg(target_arch = "wasm32")]
async fn browser_fetch(
    request: HttpRequest,
) -> Result<(web_sys::Response, FetchAbort), AuthorizationError> {
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::JsFuture;
    let (parts, body) = request.into_parts();
    let options = web_sys::RequestInit::new();
    let abort = FetchAbort::new(&options)?;
    options.set_method(parts.method.as_str());
    options.set_mode(web_sys::RequestMode::Cors);
    options.set_credentials(web_sys::RequestCredentials::Omit);
    options.set_redirect(web_sys::RequestRedirect::Error);
    if !body.is_empty() {
        options.set_body(&js_sys::Uint8Array::from(body.as_slice()));
    }
    let request = web_sys::Request::new_with_str_and_init(
        &parts.uri.to_string(),
        &options,
    )
    .map_err(|_| AuthorizationError::Setup)?;
    for (name, value) in &parts.headers {
        request
            .headers()
            .set(
                name.as_str(),
                value.to_str().map_err(|_| AuthorizationError::Setup)?,
            )
            .map_err(|_| AuthorizationError::Setup)?;
    }
    let window = web_sys::window().ok_or(AuthorizationError::Setup)?;
    let response: web_sys::Response =
        JsFuture::from(window.fetch_with_request(&request))
            .await
            .map_err(|_| AuthorizationError::Temporary)?
            .dyn_into()
            .map_err(|_| AuthorizationError::Temporary)?;
    Ok((response, abort))
}

#[cfg(target_arch = "wasm32")]
fn browser_download_body(
    response: web_sys::Response,
    abort: FetchAbort,
) -> Result<DownloadBody, AuthorizationError> {
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;
    let Some(body) = response.body() else {
        return Ok(Box::pin(futures::stream::empty()));
    };
    let reader = body
        .get_reader()
        .dyn_into::<web_sys::ReadableStreamDefaultReader>()
        .map_err(|_| AuthorizationError::Temporary)?;
    let stream = futures::stream::unfold(
        (reader, abort, js_sys::Uint8Array::new_with_length(0), 0u32),
        |(reader, abort, mut pending, mut offset)| async move {
            if offset == pending.length() {
                let result = request_with_timeout(
                    async {
                        JsFuture::from(reader.read())
                            .await
                            .map_err(|_| AuthorizationError::Temporary)
                    },
                    REQUEST_TIMEOUT,
                )
                .await;
                let result = match result {
                    Ok(result) => result,
                    Err(error) => {
                        return Some((
                            Err(error),
                            (reader, abort, pending, offset),
                        ));
                    }
                };
                let done =
                    js_sys::Reflect::get(&result, &JsValue::from_str("done"))
                        .ok()
                        .and_then(|value| value.as_bool());
                if done == Some(true) {
                    return None;
                }
                let value = match js_sys::Reflect::get(
                    &result,
                    &JsValue::from_str("value"),
                ) {
                    Ok(value) if done == Some(false) => value,
                    _ => {
                        return Some((
                            Err(AuthorizationError::Temporary),
                            (reader, abort, pending, offset),
                        ));
                    }
                };
                pending = match value.dyn_into::<js_sys::Uint8Array>() {
                    Ok(value) => value,
                    Err(_) => {
                        return Some((
                            Err(AuthorizationError::Temporary),
                            (reader, abort, pending, offset),
                        ));
                    }
                };
                offset = 0;
            }
            let end = offset
                .saturating_add(
                    crate::domain::MAX_READ_FILE_AT_RANGE_SIZE as u32,
                )
                .min(pending.length());
            let chunk = pending.subarray(offset, end).to_vec();
            Some((Ok(chunk), (reader, abort, pending, end)))
        },
    );
    Ok(Box::pin(stream))
}

#[cfg(target_arch = "wasm32")]
async fn browser_response(
    response: web_sys::Response,
    range: Option<usize>,
    prefix_limit: Option<usize>,
) -> Result<HttpResponse, AuthorizationError> {
    let status = response.status();
    let body = if range.is_some() && status != 200 && status != 206 {
        Vec::new()
    } else {
        browser_body(
            response,
            if status == 200 {
                prefix_limit.or(range)
            } else {
                range
            }
            .unwrap_or(8 * 1024 * 1024),
            range.is_some() && status == 200,
        )
        .await?
    };
    oauth2::http::Response::builder()
        .status(status)
        .body(body)
        .map_err(|_| AuthorizationError::Temporary)
}

#[cfg(target_arch = "wasm32")]
async fn browser_body(
    response: web_sys::Response,
    limit: usize,
    prefix: bool,
) -> Result<Vec<u8>, AuthorizationError> {
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;
    let Some(stream) = response.body() else {
        return Ok(Vec::new());
    };
    let reader = stream
        .get_reader()
        .dyn_into::<web_sys::ReadableStreamDefaultReader>()
        .map_err(|_| AuthorizationError::Temporary)?;
    let mut bytes = Vec::new();
    loop {
        let result = JsFuture::from(reader.read())
            .await
            .map_err(|_| AuthorizationError::Temporary)?;
        let done = js_sys::Reflect::get(&result, &JsValue::from_str("done"))
            .map_err(|_| AuthorizationError::Temporary)?
            .as_bool()
            .ok_or(AuthorizationError::Temporary)?;
        if done {
            break;
        }
        let chunk = js_sys::Reflect::get(&result, &JsValue::from_str("value"))
            .map_err(|_| AuthorizationError::Temporary)?;
        let chunk = chunk
            .dyn_into::<js_sys::Uint8Array>()
            .map_err(|_| AuthorizationError::Temporary)?;
        let previous = bytes.len();
        let length = chunk.length() as usize;
        if length > limit.saturating_sub(previous) {
            if prefix {
                let keep = limit.saturating_sub(previous);
                bytes.resize(previous + keep, 0);
                chunk
                    .subarray(0, keep as u32)
                    .copy_to(&mut bytes[previous..]);
                let _ = JsFuture::from(reader.cancel()).await;
                break;
            }
            let _ = JsFuture::from(reader.cancel()).await;
            return Err(AuthorizationError::Temporary);
        }
        bytes.resize(previous + length, 0);
        chunk.copy_to(&mut bytes[previous..]);
        if prefix && bytes.len() == limit {
            let _ = JsFuture::from(reader.cancel()).await;
            break;
        }
    }
    Ok(bytes)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    async fn stalled_response_times_out(send_headers: bool) {
        let listener =
            std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut request = [0; 4096];
            stream.read(&mut request).expect("request");
            if send_headers {
                stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nx",
                    )
                    .expect("response");
            }
            let _ = ready_tx.send(());
            let _ = release_rx.recv();
        });
        let request = oauth2::http::Request::builder()
            .uri(format!("http://{address}/token"))
            .body(Vec::new())
            .expect("request");
        let runtime = OAuthRuntime::new().expect("runtime");
        let mut request = runtime.request(request);
        assert!(matches!(
            futures::future::select(request.as_mut(), ready_rx).await,
            futures::future::Either::Right((Ok(()), _))
        ));
        let result =
            request_with_timeout(request, Duration::from_millis(50)).await;
        assert!(matches!(result, Err(AuthorizationError::Temporary)));
        release_tx.send(()).expect("release server");
        server.join().expect("server");
    }

    #[tokio::test]
    async fn stalled_response_headers_time_out() {
        stalled_response_times_out(false).await;
    }

    #[tokio::test]
    async fn stalled_response_body_times_out() {
        stalled_response_times_out(true).await;
    }

    #[tokio::test]
    async fn download_streams_large_ignored_range_before_response_finishes() {
        use futures::StreamExt;
        let listener =
            std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        let size = crate::domain::MAX_READ_FILE_AT_RANGE_SIZE + 1;
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut request = [0; 4096];
            stream.read(&mut request).expect("request");
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {size}\r\n\r\n")
                .expect("headers");
            stream.write_all(&[42; 1024]).expect("first chunk");
            release_rx.recv().expect("release");
            stream.write_all(&vec![42; size - 1024]).expect("body");
        });
        let request = oauth2::http::Request::builder()
            .uri(format!("http://{address}/file"))
            .header("Range", "bytes=0-65535")
            .body(Vec::new())
            .expect("request");
        let response = OAuthRuntime::new()
            .expect("runtime")
            .download(request)
            .await
            .expect("response");
        assert_eq!(response.status(), 200);
        let mut body = response.into_body();
        let first = tokio::time::timeout(Duration::from_secs(2), body.next())
            .await
            .expect("first chunk before server completes")
            .expect("chunk")
            .expect("body");
        assert!(!first.is_empty());
        assert!(first.len() <= crate::domain::MAX_READ_FILE_AT_RANGE_SIZE);
        release_tx.send(()).expect("release");
        let mut count = first.len();
        while let Some(chunk) = body.next().await {
            let chunk = chunk.expect("body");
            assert!(chunk.len() <= crate::domain::MAX_READ_FILE_AT_RANGE_SIZE);
            assert!(chunk.iter().all(|byte| *byte == 42));
            count += chunk.len();
        }
        assert_eq!(count, size);
        server.join().expect("server");
    }

    #[tokio::test]
    async fn ignored_range_cannot_buffer_the_full_download() {
        let listener =
            std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut request = [0; 4096];
            stream.read(&mut request).expect("request");
            stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 20\r\nConnection: close\r\n\r\n01234567890123456789"
            ).expect("response");
        });
        let request = oauth2::http::Request::builder()
            .uri(format!("http://{address}/file"))
            .header("Range", "bytes=0-3")
            .body(Vec::new())
            .expect("request");
        let result =
            OAuthRuntime::new().expect("runtime").request(request).await;
        assert_eq!(result.expect("prefix").body(), b"0123");
        server.join().expect("server");
    }

    #[tokio::test]
    async fn ignored_range_uses_the_requested_prefix_limit() {
        let listener =
            std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        let size = crate::domain::MAX_READ_FILE_AT_RANGE_SIZE + 1;
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut request = [0; 4096];
            stream.read(&mut request).expect("request");
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
                size + 1
            )
            .expect("headers");
            stream.write_all(&vec![42; size + 1]).expect("body");
        });
        let request = oauth2::http::Request::builder()
            .uri(format!("http://{address}/file"))
            .header("Range", "bytes=0-65535")
            .extension(size)
            .body(Vec::new())
            .expect("request");
        let response = OAuthRuntime::new()
            .expect("runtime")
            .request(request)
            .await
            .expect("prefix");
        assert_eq!(response.body(), &vec![42; size]);
        server.join().expect("server");
    }

    #[tokio::test]
    async fn range_error_status_is_returned_without_buffering_body() {
        let listener =
            std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut request = [0; 4096];
            stream.read(&mut request).expect("request");
            stream.write_all(
                b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 20\r\nConnection: close\r\n\r\n01234567890123456789"
            ).expect("response");
        });
        let request = oauth2::http::Request::builder()
            .uri(format!("http://{address}/file"))
            .header("Range", "bytes=0-3")
            .body(Vec::new())
            .expect("request");
        let response = OAuthRuntime::new()
            .expect("runtime")
            .request(request)
            .await
            .expect("response");
        assert_eq!(response.status(), 416);
        assert!(response.body().is_empty());
        server.join().expect("server");
    }

    #[tokio::test]
    async fn oversized_partial_response_is_rejected() {
        let listener =
            std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let address = listener.local_addr().expect("address");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut request = [0; 4096];
            stream.read(&mut request).expect("request");
            stream.write_all(
                b"HTTP/1.1 206 Partial Content\r\nContent-Length: 5\r\nConnection: close\r\n\r\n12345"
            ).expect("response");
        });
        let request = oauth2::http::Request::builder()
            .uri(format!("http://{address}/file"))
            .header("Range", "bytes=0-3")
            .extension(10usize)
            .body(Vec::new())
            .expect("request");
        assert!(matches!(
            OAuthRuntime::new().expect("runtime").request(request).await,
            Err(AuthorizationError::Temporary)
        ));
        server.join().expect("server");
    }
}

#[cfg(all(test, target_arch = "wasm32"))]
mod tests {
    use super::*;
    use wasm_bindgen::JsCast;
    use wasm_bindgen_test::wasm_bindgen_test;

    #[wasm_bindgen_test]
    async fn stalled_browser_body_times_out_and_aborts_fetch() {
        use wasm_bindgen::JsValue;
        let options = web_sys::RequestInit::new();
        let abort = FetchAbort::new(&options).expect("abort controller");
        let signal = js_sys::Reflect::get(
            options.as_ref(),
            &JsValue::from_str("signal"),
        )
        .expect("signal");
        let response = js_sys::Function::new_no_args(
            "return new Response(new ReadableStream({ start() {} }));",
        )
        .call0(&JsValue::UNDEFINED)
        .expect("response")
        .dyn_into::<web_sys::Response>()
        .expect("response type");
        let result = request_with_timeout(
            async move {
                let _abort = abort;
                browser_body(response, 4, false).await?;
                Ok(oauth2::http::Response::new(Vec::<u8>::new()))
            },
            Duration::from_millis(1),
        )
        .await;
        assert!(matches!(result, Err(AuthorizationError::Temporary)));
        assert_eq!(
            js_sys::Reflect::get(&signal, &JsValue::from_str("aborted"))
                .expect("aborted")
                .as_bool(),
            Some(true)
        );
    }

    #[wasm_bindgen_test]
    async fn browser_download_splits_large_chunks_and_aborts_on_drop() {
        use futures::StreamExt;
        use wasm_bindgen::JsValue;
        let options = web_sys::RequestInit::new();
        let abort = FetchAbort::new(&options).expect("abort controller");
        let signal = js_sys::Reflect::get(
            options.as_ref(),
            &JsValue::from_str("signal"),
        )
        .expect("signal");
        let response = js_sys::Function::new_no_args(
            "return new Response(new Uint8Array(65537));",
        )
        .call0(&JsValue::UNDEFINED)
        .expect("response")
        .dyn_into::<web_sys::Response>()
        .expect("response type");
        let mut body = browser_download_body(response, abort).expect("body");
        assert_eq!(
            body.next().await.expect("chunk").expect("bytes").len(),
            65536
        );
        assert_eq!(body.next().await.expect("chunk").expect("bytes").len(), 1);
        drop(body);
        assert_eq!(
            js_sys::Reflect::get(&signal, &JsValue::from_str("aborted"))
                .expect("aborted")
                .as_bool(),
            Some(true)
        );
    }

    #[wasm_bindgen_test]
    async fn browser_range_error_preserves_status_without_reading_body() {
        let response = js_sys::Function::new_no_args(
            "return new Response(new Uint8Array(20), {status: 416});",
        )
        .call0(&wasm_bindgen::JsValue::UNDEFINED)
        .expect("response")
        .dyn_into::<web_sys::Response>()
        .expect("response type");
        let response = browser_response(response, Some(4), None)
            .await
            .expect("response");
        assert_eq!(response.status(), 416);
        assert!(response.body().is_empty());
    }

    #[wasm_bindgen_test]
    async fn oversized_browser_stream_is_cancelled_before_buffering_it() {
        let response = js_sys::Function::new_no_args(
            "return new Response(new ReadableStream({
                start(c) { c.enqueue(new Uint8Array(20)); c.close(); }
            }));",
        )
        .call0(&wasm_bindgen::JsValue::UNDEFINED)
        .expect("response")
        .dyn_into::<web_sys::Response>()
        .expect("response type");
        assert!(matches!(
            browser_body(response, 4, false).await,
            Err(AuthorizationError::Temporary)
        ));
    }

    #[wasm_bindgen_test]
    async fn ignored_browser_range_returns_only_the_requested_prefix() {
        let response = js_sys::Function::new_no_args(
            "return new Response(new Uint8Array([0,1,2,3,4,5]));",
        )
        .call0(&wasm_bindgen::JsValue::UNDEFINED)
        .expect("response")
        .dyn_into::<web_sys::Response>()
        .expect("response type");
        assert_eq!(
            browser_body(response, 4, true).await.expect("prefix"),
            vec![0, 1, 2, 3]
        );
    }

    #[wasm_bindgen_test]
    async fn browser_ignored_range_uses_the_requested_prefix_limit() {
        let response = js_sys::Function::new_no_args(
            "return new Response(new Uint8Array(65538));",
        )
        .call0(&wasm_bindgen::JsValue::UNDEFINED)
        .expect("response")
        .dyn_into::<web_sys::Response>()
        .expect("response type");
        let response = browser_response(response, Some(65536), Some(65537))
            .await
            .expect("prefix");
        assert_eq!(response.body().len(), 65537);
    }
}

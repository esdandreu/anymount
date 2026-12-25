use super::{
    BUFFERED_RESPONSE_LIMIT, DownloadBody, DownloadResponse, OAuthRuntimePort,
    REQUEST_TIMEOUT, request_with_timeout,
};
use crate::domain::AuthorizationError;
use oauth2::{HttpRequest, HttpResponse};
use std::{future::Future, pin::Pin, time::Duration};

pub type RuntimeFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;
pub type RuntimePort = dyn OAuthRuntimePort + Send + Sync;

pub fn sleep(duration: Duration) -> tokio::time::Sleep {
    tokio::time::sleep(duration)
}

pub use OAuthNative as PlatformRuntime;

pub struct OAuthNative {
    client: reqwest::Client,
}

impl OAuthNative {
    pub fn new() -> Result<Self, AuthorizationError> {
        Ok(Self {
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|_| AuthorizationError::Setup)?,
        })
    }
}

impl OAuthRuntimePort for OAuthNative {
    fn request(
        &self,
        request: HttpRequest,
    ) -> RuntimeFuture<Result<HttpResponse, AuthorizationError>> {
        let client = self.client.clone();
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
                let mut builder =
                    oauth2::http::Response::builder().status(response.status());
                for (name, value) in response.headers() {
                    builder = builder.header(name, value);
                }
                let mut body = Vec::new();
                while let Some(chunk) = response
                    .chunk()
                    .await
                    .map_err(|_| AuthorizationError::Temporary)?
                {
                    if chunk.len() > BUFFERED_RESPONSE_LIMIT - body.len() {
                        return Err(AuthorizationError::Temporary);
                    }
                    body.extend_from_slice(&chunk);
                }
                builder
                    .body(body)
                    .map_err(|_| AuthorizationError::Temporary)
            },
            REQUEST_TIMEOUT,
        ))
    }
    fn download(
        &self,
        request: HttpRequest,
    ) -> RuntimeFuture<Result<DownloadResponse, AuthorizationError>> {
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
            let mut builder =
                oauth2::http::Response::builder().status(response.status());
            for (name, value) in response.headers() {
                builder = builder.header(name, value);
            }
            let stream = futures::stream::try_unfold(
                (response, bytes::Bytes::new()),
                |(mut response, mut pending)| async move {
                    if pending.is_empty() {
                        let Some(chunk) = request_with_timeout(
                            async {
                                response
                                    .chunk()
                                    .await
                                    .map_err(|_| AuthorizationError::Temporary)
                            },
                            REQUEST_TIMEOUT,
                        )
                        .await?
                        else {
                            return Ok(None);
                        };
                        pending = chunk;
                    }
                    let length = pending
                        .len()
                        .min(crate::domain::MAX_READ_FILE_AT_RANGE_SIZE);
                    let chunk = pending.split_to(length).to_vec();
                    Ok(Some((chunk, (response, pending))))
                },
            );
            let body: DownloadBody = Box::pin(stream);
            builder
                .body(body)
                .map_err(|_| AuthorizationError::Temporary)
        })
    }
    fn sleep(&self, duration: Duration) -> RuntimeFuture<()> {
        Box::pin(sleep(duration))
    }
    fn spawn(&self, future: RuntimeFuture<()>) {
        tokio::spawn(future);
    }
    fn now(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    }
}

#[cfg(test)]
mod tests {
    use super::super::OAuthRuntime;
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
}

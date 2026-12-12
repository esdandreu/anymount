use crate::domain::{AuthorizationError, RuntimeBounds};
use oauth2::{HttpRequest, HttpResponse};
use std::{future::Future, pin::Pin, sync::Arc, time::Duration};

#[cfg(target_arch = "wasm32")]
#[path = "runtime/oauth_browser.rs"]
mod platform;
#[cfg(not(target_arch = "wasm32"))]
#[path = "runtime/oauth_native.rs"]
mod platform;

use platform::PlatformRuntime;
pub use platform::RuntimeFuture;

// A stalled token exchange must release all callers sharing that renewal.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const BUFFERED_RESPONSE_LIMIT: usize = 8 * 1024 * 1024;

pub type DownloadBody =
    Pin<Box<dyn futures::Stream<Item = Result<Vec<u8>, AuthorizationError>>>>;
pub type DownloadResponse = oauth2::http::Response<DownloadBody>;

/// Supplies protocol-boundary I/O and time; implementations never log requests.
pub trait OAuthRuntimePort: RuntimeBounds {
    fn request(
        &self,
        request: HttpRequest,
    ) -> RuntimeFuture<Result<HttpResponse, AuthorizationError>>;
    fn download(
        &self,
        request: HttpRequest,
    ) -> RuntimeFuture<Result<DownloadResponse, AuthorizationError>>;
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

async fn request_with_timeout<T>(
    request: impl Future<Output = Result<T, AuthorizationError>>,
    duration: Duration,
) -> Result<T, AuthorizationError> {
    let timer = platform::sleep(duration);
    futures::pin_mut!(request, timer);
    match futures::future::select(request, timer).await {
        futures::future::Either::Left((result, _)) => result,
        futures::future::Either::Right(((), _)) => {
            Err(AuthorizationError::Temporary)
        }
    }
}

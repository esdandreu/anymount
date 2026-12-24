use super::{
    BUFFERED_RESPONSE_LIMIT, DownloadBody, DownloadResponse, OAuthRuntimePort,
    REQUEST_TIMEOUT, request_with_timeout,
};
use crate::domain::AuthorizationError;
use oauth2::{HttpRequest, HttpResponse};
use std::{future::Future, pin::Pin, time::Duration};

pub type RuntimeFuture<T> = Pin<Box<dyn Future<Output = T> + 'static>>;
pub type RuntimePort = dyn OAuthRuntimePort;

pub fn sleep(duration: Duration) -> gloo_timers::future::TimeoutFuture {
    gloo_timers::future::TimeoutFuture::new(
        duration.as_millis().min(u128::from(u32::MAX)) as u32,
    )
}

pub use OAuthBrowser as PlatformRuntime;

pub struct OAuthBrowser;

impl OAuthBrowser {
    pub fn new() -> Result<Self, AuthorizationError> {
        Ok(Self)
    }
}

impl OAuthRuntimePort for OAuthBrowser {
    fn request(
        &self,
        request: HttpRequest,
    ) -> RuntimeFuture<Result<HttpResponse, AuthorizationError>> {
        Box::pin(request_with_timeout(
            browser_request(request),
            REQUEST_TIMEOUT,
        ))
    }
    fn download(
        &self,
        request: HttpRequest,
    ) -> RuntimeFuture<Result<DownloadResponse, AuthorizationError>> {
        Box::pin(async move {
            let (response, abort) =
                request_with_timeout(browser_fetch(request), REQUEST_TIMEOUT)
                    .await?;
            let builder = browser_response_headers(&response)?;
            let stream =
                browser_download_body(response, abort, REQUEST_TIMEOUT)?;
            builder
                .body(stream)
                .map_err(|_| AuthorizationError::Temporary)
        })
    }
    fn sleep(&self, duration: Duration) -> RuntimeFuture<()> {
        Box::pin(sleep(duration))
    }
    fn spawn(&self, future: RuntimeFuture<()>) {
        wasm_bindgen_futures::spawn_local(future);
    }
    fn now(&self) -> u64 {
        (js_sys::Date::now() / 1000.0) as u64
    }
}

struct FetchAbort(js_sys::Object);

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
async fn browser_request(
    request: HttpRequest,
) -> Result<HttpResponse, AuthorizationError> {
    let (response, _abort) = browser_fetch(request).await?;
    let builder = browser_response_headers(&response)?;
    let body = browser_body(response, BUFFERED_RESPONSE_LIMIT).await?;
    builder
        .body(body)
        .map_err(|_| AuthorizationError::Temporary)
}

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
            .append(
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

fn browser_download_body(
    response: web_sys::Response,
    abort: FetchAbort,
    timeout: Duration,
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
    let stream = futures::stream::try_unfold(
        (reader, abort, js_sys::Uint8Array::new_with_length(0), 0u32),
        move |(reader, abort, mut pending, mut offset)| async move {
            if offset == pending.length() {
                let result = request_with_timeout(
                    async {
                        JsFuture::from(reader.read())
                            .await
                            .map_err(|_| AuthorizationError::Temporary)
                    },
                    timeout,
                )
                .await?;
                let done =
                    js_sys::Reflect::get(&result, &JsValue::from_str("done"))
                        .ok()
                        .and_then(|value| value.as_bool())
                        .ok_or(AuthorizationError::Temporary)?;
                if done {
                    return Ok(None);
                }
                pending =
                    js_sys::Reflect::get(&result, &JsValue::from_str("value"))
                        .map_err(|_| AuthorizationError::Temporary)?
                        .dyn_into::<js_sys::Uint8Array>()
                        .map_err(|_| AuthorizationError::Temporary)?;
                offset = 0;
            }
            let end = offset
                .saturating_add(
                    crate::domain::MAX_READ_FILE_AT_RANGE_SIZE as u32,
                )
                .min(pending.length());
            let chunk = pending.subarray(offset, end).to_vec();
            Ok(Some((chunk, (reader, abort, pending, end))))
        },
    );
    Ok(Box::pin(stream))
}

fn browser_response_headers(
    response: &web_sys::Response,
) -> Result<oauth2::http::response::Builder, AuthorizationError> {
    let mut builder =
        oauth2::http::Response::builder().status(response.status());
    let headers = js_sys::try_iter(response.headers().as_ref())
        .map_err(|_| AuthorizationError::Temporary)?
        .ok_or(AuthorizationError::Temporary)?;
    for pair in headers {
        let pair = js_sys::Array::from(
            &pair.map_err(|_| AuthorizationError::Temporary)?,
        );
        let name = pair
            .get(0)
            .as_string()
            .ok_or(AuthorizationError::Temporary)?;
        let value = pair
            .get(1)
            .as_string()
            .ok_or(AuthorizationError::Temporary)?;
        builder = builder.header(name, value);
    }
    Ok(builder)
}

async fn browser_body(
    response: web_sys::Response,
    limit: usize,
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
        if length > limit - previous {
            return Err(AuthorizationError::Temporary);
        }
        bytes.resize(previous + length, 0);
        chunk.copy_to(&mut bytes[previous..]);
    }
    Ok(bytes)
}

#[cfg(test)]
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
                browser_body(response, 4).await?;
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
        let mut body = browser_download_body(response, abort, REQUEST_TIMEOUT)
            .expect("body");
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
    fn browser_preserves_exposed_response_headers() {
        let response = js_sys::Function::new_no_args(
            "return new Response('{}', {headers: {'Content-Type': 'application/json'}});",
        )
        .call0(&wasm_bindgen::JsValue::UNDEFINED)
        .expect("response")
        .dyn_into::<web_sys::Response>()
        .expect("response type");
        let response = browser_response_headers(&response)
            .expect("headers")
            .body(())
            .expect("response");
        assert_eq!(response.headers()["content-type"], "application/json");
    }

    #[wasm_bindgen_test]
    async fn stalled_browser_download_aborts_and_ends_on_error() {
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
            "return new Response(new ReadableStream({ start() {} }));",
        )
        .call0(&JsValue::UNDEFINED)
        .expect("response")
        .dyn_into::<web_sys::Response>()
        .expect("response type");
        let mut body =
            browser_download_body(response, abort, Duration::from_millis(1))
                .expect("body");
        assert!(matches!(
            body.next().await,
            Some(Err(AuthorizationError::Temporary))
        ));
        assert_eq!(
            js_sys::Reflect::get(&signal, &JsValue::from_str("aborted"))
                .expect("aborted")
                .as_bool(),
            Some(true)
        );
        assert!(body.next().await.is_none());
    }

    #[wasm_bindgen_test]
    async fn oversized_browser_stream_is_rejected_before_buffering_it() {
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
            browser_body(response, 4).await,
            Err(AuthorizationError::Temporary)
        ));
    }
}

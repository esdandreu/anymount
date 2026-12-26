use crate::domain::{WriteFileError, WriteFileSession};
use async_trait::async_trait;
use futures::{future::poll_fn, io::AsyncWrite};
use std::cell::Cell;
use std::io;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll};

pub struct WorkspaceWriteSession<'a> {
    inner: Box<dyn WriteFileSession + 'a>,
    connected: Rc<Cell<bool>>,
    failure: Option<WriteFileError>,
    sealed: bool,
    finished: bool,
}

impl<'a> WorkspaceWriteSession<'a> {
    pub fn new(
        inner: Box<dyn WriteFileSession + 'a>,
        connected: Rc<Cell<bool>>,
    ) -> Self {
        Self {
            inner,
            connected,
            failure: None,
            sealed: false,
            finished: false,
        }
    }

    fn check(&mut self) -> Result<(), WriteFileError> {
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        if !self.connected.get() {
            self.failure = Some(WriteFileError::Disconnected);
            return Err(WriteFileError::Disconnected);
        }
        Ok(())
    }

    fn observe<T>(
        &mut self,
        result: Poll<io::Result<T>>,
    ) -> Poll<io::Result<T>> {
        if let Poll::Ready(Err(error)) = &result {
            if error.kind() == io::ErrorKind::PermissionDenied {
                self.connected.set(false);
            }
            self.failure = Some(WriteFileError::from(error));
        }
        result
    }
}

impl AsyncWrite for WorkspaceWriteSession<'_> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        if let Err(error) = self.check() {
            return Poll::Ready(Err(error.into()));
        }
        if self.sealed {
            return Poll::Ready(Err(closed().into()));
        }
        let result = Pin::new(&mut *self.inner).poll_write(cx, bytes);
        self.observe(result)
    }

    fn poll_flush(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<io::Result<()>> {
        if let Err(error) = self.check() {
            return Poll::Ready(Err(error.into()));
        }
        let result = Pin::new(&mut *self.inner).poll_flush(cx);
        self.observe(result)
    }

    fn poll_close(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<io::Result<()>> {
        self.sealed = true;
        if let Err(error) = self.check() {
            return Poll::Ready(Err(error.into()));
        }
        let result = Pin::new(&mut *self.inner).poll_close(cx);
        self.observe(result)
    }
}

#[async_trait(?Send)]
impl WriteFileSession for WorkspaceWriteSession<'_> {
    async fn finish(&mut self) -> Result<(), WriteFileError> {
        self.sealed = true;
        if self.finished {
            return Ok(());
        }
        self.check()?;
        let result = {
            let connected = &self.connected;
            let mut finish = self.inner.finish();
            poll_fn(|cx| {
                if !connected.get() {
                    return Poll::Ready(Err(WriteFileError::Disconnected));
                }
                finish.as_mut().poll(cx)
            })
            .await
        };
        if let Err(error) = &result {
            if matches!(error, WriteFileError::PermissionDenied) {
                self.connected.set(false);
            }
            self.failure = Some(error.clone());
        } else {
            self.finished = true;
        }
        result
    }

    async fn abort(&mut self) -> Result<(), WriteFileError> {
        self.sealed = true;
        let result = self.inner.abort().await;
        if matches!(result, Err(WriteFileError::PermissionDenied)) {
            self.connected.set(false);
        }
        result
    }
}

fn closed() -> WriteFileError {
    WriteFileError::Failed {
        message: "write session is closed".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::BrowserWorkspace;
    use super::*;
    use crate::domain::{StartWriteFileError, Storage};
    use crate::test_utils::{
        browser_connector, browser_storage, mocks::FakeBrowserDirectoryHandle,
    };
    use futures::{FutureExt, io::AsyncWriteExt};
    use js_sys::{Array, Function, Promise, Reflect, Uint8Array};
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;
    use wasm_bindgen_test::wasm_bindgen_test;

    fn workspace(handle: &JsValue) -> BrowserWorkspace {
        BrowserWorkspace::new(Rc::from(browser_storage(handle.clone())))
    }

    fn get(handle: &JsValue, key: &str) -> JsValue {
        Reflect::get(handle, &JsValue::from_str(key)).expect("fake field")
    }

    fn set(handle: &JsValue, key: &str, value: JsValue) {
        Reflect::set(handle, &JsValue::from_str(key), &value)
            .expect("set fake field");
    }

    fn release(handle: &JsValue, key: &str) {
        get(handle, key)
            .dyn_into::<Function>()
            .expect("release function")
            .call0(handle)
            .expect("release promise");
    }

    fn path() -> crate::domain::StoragePath {
        crate::domain::StoragePath::try_from(std::path::PathBuf::from(
            "file.bin",
        ))
        .expect("path")
    }

    #[wasm_bindgen_test]
    async fn start_failures_are_typed_and_only_permission_denials_disconnect() {
        for phase in ["rejectGetFileHandle", "rejectCreateWritable"] {
            for name in [
                "NotAllowedError",
                "NotFoundError",
                "TypeMismatchError",
                "OperationError",
            ] {
                let handle =
                    JsValue::from(FakeBrowserDirectoryHandle::default());
                let workspace = workspace(&handle);
                workspace.connect(false).await.expect("connect");
                set(&handle, phase, JsValue::from_str(name));
                let error = workspace
                    .start_write_file(path())
                    .await
                    .err()
                    .expect("start failure");
                match error {
                    StartWriteFileError::PermissionDenied => {
                        assert_eq!(name, "NotAllowedError");
                    }
                    StartWriteFileError::NotFound => {
                        assert_eq!(name, "NotFoundError");
                    }
                    StartWriteFileError::NotAFile => {
                        assert_eq!(name, "TypeMismatchError");
                    }
                    StartWriteFileError::Failed { message } => {
                        assert_eq!(name, "OperationError");
                        assert_eq!(message, "denied");
                    }
                    error => panic!("unexpected start error: {error:?}"),
                }
                assert_eq!(workspace.is_connected(), name != "NotAllowedError");
                assert_eq!(get(&handle, "writes").as_f64(), Some(0.0));
                assert_eq!(get(&handle, "closes").as_f64(), Some(0.0));
                assert_eq!(get(&handle, "aborts").as_f64(), Some(0.0));
            }
        }
    }

    #[wasm_bindgen_test]
    async fn disconnection_during_start_aborts_the_new_session() {
        let handle = JsValue::from(FakeBrowserDirectoryHandle::default());
        set(&handle, "holdStart", JsValue::TRUE);
        let workspace = workspace(&handle);
        workspace.connect(false).await.expect("connect");
        let mut start = Box::pin(workspace.start_write_file(path()));
        assert!(start.as_mut().now_or_never().is_none());
        workspace.disconnect();
        release(&handle, "releaseStart");
        assert!(matches!(
            start.await,
            Err(StartWriteFileError::Disconnected)
        ));
        assert_eq!(get(&handle, "aborts").as_f64(), Some(1.0));
        assert_eq!(get(&handle, "closes").as_f64(), Some(0.0));
        assert!(get(&handle, "committed").is_null());
    }

    #[wasm_bindgen_test]
    async fn finish_waits_for_close_and_resumes_without_duplicate_commit() {
        let handle = JsValue::from(FakeBrowserDirectoryHandle::default());
        set(&handle, "holdClose", JsValue::TRUE);
        let storage = workspace(&handle);
        storage.connect(false).await.expect("connect");
        let mut session =
            storage.start_write_file(path()).await.expect("start");
        session.write_all(b"content").await.expect("write");
        session.flush().await.expect("flush");
        assert!(session.finish().now_or_never().is_none());
        assert_eq!(get(&handle, "closes").as_f64(), Some(1.0));
        assert!(get(&handle, "committed").is_null());
        assert!(session.abort().await.is_err());
        release(&handle, "releaseClose");
        session.finish().await.expect("resume finish");
        session.finish().await.expect("repeat finish");
        assert_eq!(get(&handle, "closes").as_f64(), Some(1.0));
        assert_eq!(
            Uint8Array::new(&get(&handle, "committed")).to_vec(),
            b"content"
        );
    }

    #[wasm_bindgen_test]
    async fn abort_preserves_pending_write_denial_across_cancellation() {
        for (hold, resume) in
            [("holdWrite", "releaseWrite"), ("holdAbort", "releaseAbort")]
        {
            let handle = JsValue::from(FakeBrowserDirectoryHandle::default());
            let workspace = workspace(&handle);
            workspace.connect(false).await.expect("connect");
            let mut session =
                workspace.start_write_file(path()).await.expect("start");
            set(&handle, "rejectWrite", JsValue::from_str("NotAllowedError"));
            set(&handle, hold, JsValue::TRUE);
            session.write_all(b"discard").await.expect("accept write");

            assert!(session.abort().now_or_never().is_none());
            assert_eq!(get(&handle, "aborts").as_f64(), Some(1.0));
            JsFuture::from(Promise::resolve(&JsValue::UNDEFINED))
                .await
                .expect("settle ready promises");
            assert!(session.abort().now_or_never().is_none());
            assert!(session.finish().await.is_err());
            release(&handle, resume);
            assert!(matches!(
                session.abort().await,
                Err(WriteFileError::PermissionDenied)
            ));
            assert!(!workspace.is_connected());
            assert_eq!(Array::from(&get(&handle, "chunks")).length(), 0);
            assert!(get(&handle, "committed").is_null());
            session.abort().await.expect("repeat completed cleanup");
            assert_eq!(get(&handle, "aborts").as_f64(), Some(1.0));
        }
    }

    #[wasm_bindgen_test]
    async fn pending_write_denial_survives_cleanup_failure() {
        let handle = JsValue::from(FakeBrowserDirectoryHandle::default());
        let workspace = workspace(&handle);
        workspace.connect(false).await.expect("connect");
        let mut session =
            workspace.start_write_file(path()).await.expect("start");
        set(&handle, "rejectWrite", JsValue::from_str("NotAllowedError"));
        set(&handle, "rejectAbort", JsValue::from_str("OperationError"));
        session.write_all(b"discard").await.expect("accept write");

        assert!(matches!(
            session.abort().await,
            Err(WriteFileError::PermissionDenied)
        ));
        assert!(!workspace.is_connected());
        set(&handle, "rejectAbort", JsValue::UNDEFINED);
        session.abort().await.expect("retry failed cleanup");
        assert_eq!(get(&handle, "aborts").as_f64(), Some(2.0));
        assert!(get(&handle, "committed").is_null());
    }

    #[wasm_bindgen_test]
    async fn permission_denials_disconnect_at_write_finish_and_abort() {
        for phase in ["rejectWrite", "rejectClose", "rejectAbort"] {
            let handle = JsValue::from(FakeBrowserDirectoryHandle::default());
            let workspace = workspace(&handle);
            workspace.connect(false).await.expect("connect");
            let mut session =
                workspace.start_write_file(path()).await.expect("start");
            set(&handle, phase, JsValue::from_str("NotAllowedError"));
            match phase {
                "rejectWrite" => {
                    session
                        .write_all(b"data")
                        .await
                        .expect("accept buffered input");
                    assert_eq!(
                        session.flush().await.expect_err("write denial").kind(),
                        io::ErrorKind::PermissionDenied
                    );
                    assert!(matches!(
                        session.finish().await,
                        Err(WriteFileError::PermissionDenied)
                    ));
                    assert_eq!(get(&handle, "closes").as_f64(), Some(0.0));
                }
                "rejectClose" => assert!(matches!(
                    session.finish().await,
                    Err(WriteFileError::PermissionDenied)
                )),
                _ => assert!(matches!(
                    session.abort().await,
                    Err(WriteFileError::PermissionDenied)
                )),
            }
            assert!(!workspace.is_connected());
            assert!(get(&handle, "committed").is_null());
            set(&handle, "rejectAbort", JsValue::UNDEFINED);
            session.abort().await.expect("cleanup while disconnected");
        }
    }

    #[wasm_bindgen_test]
    async fn disconnection_blocks_existing_sessions_and_pending_finish() {
        let handle = JsValue::from(FakeBrowserDirectoryHandle::default());
        set(&handle, "holdWrite", JsValue::TRUE);
        let workspace = workspace(&handle);
        workspace.connect(false).await.expect("connect");
        let mut session =
            workspace.start_write_file(path()).await.expect("start");
        session.write_all(b"data").await.expect("accept write");
        assert!(session.finish().now_or_never().is_none());
        workspace.disconnect();
        release(&handle, "releaseWrite");
        assert!(matches!(
            session.finish().await,
            Err(WriteFileError::Disconnected)
        ));
        assert_eq!(
            session
                .write(b"late")
                .await
                .expect_err("disconnected")
                .kind(),
            io::ErrorKind::NotConnected
        );
        workspace.connect(false).await.expect("reconnect");
        assert!(session.finish().await.is_err());
        session.abort().await.expect("abort");
        assert_eq!(get(&handle, "closes").as_f64(), Some(0.0));
        assert!(get(&handle, "committed").is_null());
    }

    #[wasm_bindgen_test]
    async fn close_waits_for_pending_output_without_committing() {
        let handle = JsValue::from(FakeBrowserDirectoryHandle::default());
        set(&handle, "holdWrite", JsValue::TRUE);
        let storage = workspace(&handle);
        storage.connect(false).await.expect("connect");
        let mut session =
            storage.start_write_file(path()).await.expect("start");
        session.write_all(b"data").await.expect("accept input");
        assert!(session.close().now_or_never().is_none());
        assert!(session.write(b"late").await.is_err());
        assert_eq!(get(&handle, "closes").as_f64(), Some(0.0));
        release(&handle, "releaseWrite");
        session.close().await.expect("resume close");
        assert!(get(&handle, "committed").is_null());
        session.finish().await.expect("finish sealed session");
        assert_eq!(
            Uint8Array::new(&get(&handle, "committed")).to_vec(),
            b"data"
        );
    }

    #[wasm_bindgen_test]
    async fn text_helper_preserves_start_error_names_and_messages() {
        for phase in ["rejectGetFileHandle", "rejectCreateWritable"] {
            for (name, expected_name, message) in [
                (
                    "NotAllowedError",
                    "NotAllowedError",
                    "storage permission denied",
                ),
                ("NotFoundError", "NotFoundError", "storage entry not found"),
                ("TypeMismatchError", "Error", "path is not a file"),
                (
                    "OperationError",
                    "Error",
                    "storage operation failed: denied",
                ),
            ] {
                let handle =
                    JsValue::from(FakeBrowserDirectoryHandle::default());
                let api = super::super::BrowserDriverApi::new();
                assert!(
                    api.restore_workspace(
                        "workspace".into(),
                        "workspace".into(),
                        &browser_connector(handle.clone()),
                    )
                    .await
                    .expect("restore workspace")
                );
                set(&handle, phase, JsValue::from_str(name));
                let error = api
                    .write_text(
                        "workspace".into(),
                        "file.txt".into(),
                        "content".into(),
                    )
                    .await
                    .expect_err("start failure")
                    .dyn_into::<js_sys::Error>()
                    .expect("JavaScript error");
                assert_eq!(error.name(), expected_name);
                assert_eq!(error.message(), message);
                assert_eq!(
                    api.is_connected("workspace".into())
                        .expect("connection state"),
                    name != "NotAllowedError"
                );
                assert_eq!(get(&handle, "writes").as_f64(), Some(0.0));
                assert_eq!(get(&handle, "closes").as_f64(), Some(0.0));
                assert_eq!(get(&handle, "aborts").as_f64(), Some(0.0));
                assert!(get(&handle, "committed").is_null());
            }
        }
    }

    #[wasm_bindgen_test]
    async fn text_helper_aborts_on_write_or_commit_failure_and_preserves_permission_name()
     {
        for phase in ["rejectWrite", "rejectClose"] {
            let handle = JsValue::from(FakeBrowserDirectoryHandle::default());
            let api = super::super::BrowserDriverApi::new();
            assert!(
                api.restore_workspace(
                    "workspace".into(),
                    "workspace".into(),
                    &browser_connector(handle.clone()),
                )
                .await
                .expect("restore workspace")
            );
            set(&handle, phase, JsValue::from_str("NotAllowedError"));
            let error = api
                .write_text(
                    "workspace".into(),
                    "file.txt".into(),
                    "content".into(),
                )
                .await
                .expect_err("write failure")
                .dyn_into::<js_sys::Error>()
                .expect("JavaScript error");
            assert_eq!(error.name(), "NotAllowedError");
            assert!(
                !api.is_connected("workspace".into())
                    .expect("connection state")
            );
            assert_eq!(get(&handle, "aborts").as_f64(), Some(1.0));
            assert!(get(&handle, "committed").is_null());
        }
    }
}

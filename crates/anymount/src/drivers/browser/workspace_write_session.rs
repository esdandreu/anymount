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
    use super::super::{BrowserDriverApi, BrowserWorkspace};
    use super::*;
    use crate::{
        domain::{AccessMode, StartWriteFileError, Storage, StoragePath},
        drivers::adapters::JsStorageConnector,
        test_utils::mocks::FakeStorage,
    };
    use futures::{FutureExt, channel::oneshot, io::AsyncWriteExt};
    use wasm_bindgen::JsCast;
    use wasm_bindgen_test::wasm_bindgen_test;

    async fn workspace(storage: &FakeStorage) -> BrowserWorkspace {
        let workspace = BrowserWorkspace::new(Rc::new(storage.clone()));
        assert!(workspace.connect(false).await.expect("connect"));
        workspace
    }

    fn path() -> StoragePath {
        StoragePath::try_from(std::path::PathBuf::from("file.bin"))
            .expect("path")
    }

    fn start_errors() -> [(StartWriteFileError, &'static str, &'static str); 4]
    {
        [
            (
                StartWriteFileError::PermissionDenied,
                "NotAllowedError",
                "storage permission denied",
            ),
            (
                StartWriteFileError::NotFound,
                "NotFoundError",
                "storage entry not found",
            ),
            (StartWriteFileError::NotAFile, "Error", "path is not a file"),
            (
                StartWriteFileError::Failed {
                    message: "denied".into(),
                },
                "Error",
                "storage operation failed: denied",
            ),
        ]
    }

    #[wasm_bindgen_test]
    async fn start_failures_disconnect_only_on_permission_denial() {
        for (error, name, message) in start_errors() {
            let storage = FakeStorage::default();
            let workspace = workspace(&storage).await;
            storage.0.start_error.set(Some(error));
            let error = workspace
                .start_write_file(path())
                .await
                .err()
                .expect("start failure");
            assert_eq!(error.to_string(), message);
            assert_eq!(workspace.is_connected(), name != "NotAllowedError");
            assert!(storage.0.writes.borrow().events.is_empty());
        }
    }

    #[wasm_bindgen_test]
    async fn disconnection_during_start_aborts_the_new_session() {
        let storage = FakeStorage::default();
        let workspace = workspace(&storage).await;
        let (release, gate) = oneshot::channel();
        storage.0.start_gate.replace(Some(gate));
        let mut start = Box::pin(workspace.start_write_file(path()));
        assert!(start.as_mut().now_or_never().is_none());
        workspace.disconnect();
        release.send(()).expect("release start");
        assert!(matches!(
            start.await,
            Err(StartWriteFileError::Disconnected)
        ));
        let writes = storage.0.writes.borrow();
        assert_eq!(writes.events, ["abort"]);
        assert!(writes.committed.is_none());
    }

    #[wasm_bindgen_test]
    async fn finish_resumes_without_duplicate_commit() {
        let storage = FakeStorage::default();
        let workspace = workspace(&storage).await;
        let mut session =
            workspace.start_write_file(path()).await.expect("start");
        session.write_all(b"content").await.expect("write");
        session.flush().await.expect("flush");
        storage.0.writes.borrow_mut().delay_finish = true;
        assert!(session.finish().now_or_never().is_none());
        assert!(storage.0.writes.borrow().committed.is_none());
        storage.0.writes.borrow_mut().release();
        session.finish().await.expect("resume finish");
        session.finish().await.expect("repeat finish");
        assert!(session.abort().await.is_err());
        let writes = storage.0.writes.borrow();
        assert_eq!(
            writes
                .events
                .iter()
                .filter(|&&event| event == "finish")
                .count(),
            1
        );
        assert_eq!(writes.committed.as_deref(), Some(&b"content"[..]));
    }

    #[wasm_bindgen_test]
    async fn resumed_abort_observes_permission_denial() {
        let storage = FakeStorage::default();
        let workspace = workspace(&storage).await;
        let mut session =
            workspace.start_write_file(path()).await.expect("start");
        session.write_all(b"discard").await.expect("write");
        {
            let mut writes = storage.0.writes.borrow_mut();
            writes.delay_abort = true;
            writes.abort_error = Some(WriteFileError::PermissionDenied);
        }
        assert!(session.abort().now_or_never().is_none());
        assert!(session.finish().await.is_err());
        storage.0.writes.borrow_mut().release();
        assert!(matches!(
            session.abort().await,
            Err(WriteFileError::PermissionDenied)
        ));
        assert!(!workspace.is_connected());
        storage.0.writes.borrow_mut().abort_error = None;
        session.abort().await.expect("retry cleanup");
        let writes = storage.0.writes.borrow();
        assert!(writes.staged.is_empty());
        assert!(writes.committed.is_none());
    }

    #[wasm_bindgen_test]
    async fn permission_denials_disconnect_at_write_finish_and_abort() {
        for phase in ["write", "finish", "abort"] {
            let storage = FakeStorage::default();
            let workspace = workspace(&storage).await;
            let mut session =
                workspace.start_write_file(path()).await.expect("start");
            match phase {
                "write" => {
                    storage.0.writes.borrow_mut().write_error =
                        Some(WriteFileError::PermissionDenied);
                    assert_eq!(
                        session
                            .write(b"data")
                            .await
                            .expect_err("write denial")
                            .kind(),
                        io::ErrorKind::PermissionDenied
                    );
                    assert!(matches!(
                        session.finish().await,
                        Err(WriteFileError::PermissionDenied)
                    ));
                }
                "finish" => {
                    storage.0.writes.borrow_mut().finish_error =
                        Some(WriteFileError::PermissionDenied);
                    assert!(matches!(
                        session.finish().await,
                        Err(WriteFileError::PermissionDenied)
                    ));
                }
                _ => {
                    storage.0.writes.borrow_mut().abort_error =
                        Some(WriteFileError::PermissionDenied);
                    assert!(matches!(
                        session.abort().await,
                        Err(WriteFileError::PermissionDenied)
                    ));
                }
            }
            assert!(!workspace.is_connected());
            assert!(storage.0.writes.borrow().committed.is_none());
            storage.0.writes.borrow_mut().abort_error = None;
            session.abort().await.expect("cleanup while disconnected");
        }
    }

    #[wasm_bindgen_test]
    async fn disconnection_blocks_existing_sessions_and_pending_finish() {
        let storage = FakeStorage::default();
        let workspace = workspace(&storage).await;
        let mut session =
            workspace.start_write_file(path()).await.expect("start");
        session.write_all(b"data").await.expect("write");
        storage.0.writes.borrow_mut().delay_finish = true;
        assert!(session.finish().now_or_never().is_none());
        workspace.disconnect();
        storage.0.writes.borrow_mut().release();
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
        assert!(storage.0.writes.borrow().committed.is_none());
    }

    #[wasm_bindgen_test]
    async fn close_seals_input_without_committing() {
        let storage = FakeStorage::default();
        let workspace = workspace(&storage).await;
        let mut session =
            workspace.start_write_file(path()).await.expect("start");
        session.write_all(b"data").await.expect("write");
        session.close().await.expect("close");
        assert!(session.write(b"late").await.is_err());
        assert!(storage.0.writes.borrow().committed.is_none());
        session.finish().await.expect("finish sealed session");
        assert_eq!(
            storage.0.writes.borrow().committed.as_deref(),
            Some(&b"data"[..])
        );
    }

    #[wasm_bindgen_test]
    async fn text_helper_preserves_start_error_names_and_messages() {
        for (error, name, message) in start_errors() {
            let storage = FakeStorage::default();
            let connector = JsStorageConnector::from_test_connector(
                Box::new(storage.clone()),
                AccessMode::ReadWrite,
            );
            let api = BrowserDriverApi::new();
            assert!(
                api.restore_workspace(
                    "workspace".into(),
                    "workspace".into(),
                    &connector
                )
                .await
                .expect("restore workspace")
            );
            storage.0.start_error.set(Some(error));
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
            assert_eq!(error.name(), name);
            assert_eq!(error.message(), message);
            assert_eq!(
                api.is_connected("workspace".into())
                    .expect("connection state"),
                name != "NotAllowedError"
            );
            assert!(storage.0.writes.borrow().events.is_empty());
        }
    }

    #[wasm_bindgen_test]
    async fn text_helper_aborts_on_write_or_commit_failure_and_preserves_permission_name()
     {
        for fails_on_write in [true, false] {
            let storage = FakeStorage::default();
            let connector = JsStorageConnector::from_test_connector(
                Box::new(storage.clone()),
                AccessMode::ReadWrite,
            );
            let api = BrowserDriverApi::new();
            assert!(
                api.restore_workspace(
                    "workspace".into(),
                    "workspace".into(),
                    &connector
                )
                .await
                .expect("restore workspace")
            );
            {
                let mut writes = storage.0.writes.borrow_mut();
                let error = if fails_on_write {
                    &mut writes.write_error
                } else {
                    &mut writes.finish_error
                };
                *error = Some(WriteFileError::PermissionDenied);
            }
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
            assert_eq!(error.message(), "storage permission denied");
            assert!(
                !api.is_connected("workspace".into())
                    .expect("connection state")
            );
            let writes = storage.0.writes.borrow();
            assert_eq!(
                writes
                    .events
                    .iter()
                    .filter(|&&event| event == "abort")
                    .count(),
                1
            );
            assert!(writes.committed.is_none());
        }
    }
}

use super::{FileSystem, file_system_browser::call};
use crate::domain::{WriteFileError, WriteFileSession};
use async_trait::async_trait;
use futures::{Future, future::poll_fn, io::AsyncWrite};
use js_sys::{Array, Promise, Uint8Array};
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;

const WRITE_CHUNK_SIZE: usize = 65536;

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Open,
    Sealed,
    Finishing,
    Finished,
    Aborting,
    Aborted,
}

pub struct WriteSession<'a> {
    storage: &'a FileSystem,
    writable: JsValue,
    pending: Option<JsFuture>,
    aborting_write: Option<JsFuture>,
    state: State,
    failure: Option<WriteFileError>,
}

impl<'a> WriteSession<'a> {
    pub fn new(storage: &'a FileSystem, writable: JsValue) -> Self {
        Self {
            storage,
            writable,
            pending: None,
            aborting_write: None,
            state: State::Open,
            failure: None,
        }
    }

    fn start(
        &mut self,
        method: &str,
        args: &Array,
    ) -> Result<(), WriteFileError> {
        let promise = call(&self.writable, method, args)
            .and_then(|value| {
                value.dyn_into::<Promise>().map_err(|_| {
                    JsValue::from_str("browser API did not return a promise")
                })
            })
            .map_err(|error| self.storage.write_error(error))?;
        self.pending = Some(JsFuture::from(promise));
        Ok(())
    }

    fn poll_pending(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<(), WriteFileError>> {
        let Some(pending) = &mut self.pending else {
            return Poll::Ready(Ok(()));
        };
        let result = std::task::ready!(Pin::new(pending).poll(cx));
        self.pending = None;
        Poll::Ready(
            result
                .map(|_| ())
                .map_err(|error| self.storage.write_error(error)),
        )
    }

    fn remember(&mut self, error: WriteFileError) -> io::Error {
        self.failure = Some(error.clone());
        error.into()
    }
}

impl AsyncWrite for WriteSession<'_> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        if let Some(error) = &self.failure {
            return Poll::Ready(Err(error.clone().into()));
        }
        if self.state != State::Open {
            return Poll::Ready(Err(closed().into()));
        }
        if let Err(error) = std::task::ready!(self.poll_pending(cx)) {
            return Poll::Ready(Err(self.remember(error)));
        }
        if bytes.is_empty() {
            return Poll::Ready(Ok(0));
        }
        let count = bytes.len().min(WRITE_CHUNK_SIZE);
        let chunk = Uint8Array::from(&bytes[..count]);
        if let Err(error) = self.start("write", &Array::of1(&chunk)) {
            return Poll::Ready(Err(self.remember(error)));
        }
        Poll::Ready(Ok(count))
    }

    fn poll_flush(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<io::Result<()>> {
        if let Some(error) = &self.failure {
            return Poll::Ready(Err(error.clone().into()));
        }
        if !matches!(self.state, State::Open | State::Sealed | State::Finished)
        {
            return Poll::Ready(Err(closed().into()));
        }
        match std::task::ready!(self.poll_pending(cx)) {
            Ok(()) => Poll::Ready(Ok(())),
            Err(error) => Poll::Ready(Err(self.remember(error))),
        }
    }

    fn poll_close(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<io::Result<()>> {
        if self.state == State::Open {
            self.state = State::Sealed;
        }
        self.poll_flush(cx)
    }
}

#[async_trait(?Send)]
impl WriteFileSession for WriteSession<'_> {
    async fn finish(&mut self) -> Result<(), WriteFileError> {
        if self.state == State::Finished {
            return Ok(());
        }
        if matches!(self.state, State::Aborting | State::Aborted) {
            return Err(closed());
        }
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        if self.state != State::Finishing {
            self.state = State::Sealed;
            if let Err(error) = poll_fn(|cx| self.poll_pending(cx)).await {
                self.failure = Some(error.clone());
                return Err(error);
            }
            if let Err(error) = self.start("close", &Array::new()) {
                self.failure = Some(error.clone());
                return Err(error);
            }
            self.state = State::Finishing;
        }
        match poll_fn(|cx| self.poll_pending(cx)).await {
            Ok(()) => {
                self.state = State::Finished;
                Ok(())
            }
            Err(error) => {
                self.state = State::Sealed;
                self.failure = Some(error.clone());
                Err(error)
            }
        }
    }

    async fn abort(&mut self) -> Result<(), WriteFileError> {
        if self.state == State::Aborted {
            return Ok(());
        }
        if matches!(self.state, State::Finishing | State::Finished) {
            return Err(closed());
        }
        if self.state != State::Aborting {
            if self.pending.is_some() {
                self.aborting_write = self.pending.take();
            }
            self.state = State::Sealed;
            self.failure = Some(closed());
            self.start("abort", &Array::new())?;
            self.state = State::Aborting;
        }
        let write_result = poll_fn(|cx| {
            let Some(write) = &mut self.aborting_write else {
                return Poll::Ready(Ok(()));
            };
            let result = std::task::ready!(Pin::new(write).poll(cx));
            self.aborting_write = None;
            Poll::Ready(result.map(|_| ()))
        })
        .await;
        if let Err(error) = write_result {
            self.failure = Some(self.storage.write_error(error));
        }
        let result = poll_fn(|cx| self.poll_pending(cx)).await;
        self.state = if result.is_ok() {
            State::Aborted
        } else {
            State::Sealed
        };
        if matches!(self.failure, Some(WriteFileError::PermissionDenied)) {
            return Err(WriteFileError::PermissionDenied);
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
    use super::{WRITE_CHUNK_SIZE, WriteSession};
    use crate::domain::{
        StartWriteFileError, Storage, StoragePath, WriteFileError,
        WriteFileSession,
    };
    use crate::storages::LocalStorage;
    use crate::test_utils::mocks::FakeBrowserDirectoryHandle;
    use futures::{FutureExt, io::AsyncWriteExt};
    use js_sys::{Array, Function, Promise, Reflect, Uint8Array};
    use std::path::PathBuf;
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;
    use wasm_bindgen_test::wasm_bindgen_test;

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

    fn path() -> StoragePath {
        StoragePath::try_from(PathBuf::from("file.bin")).expect("path")
    }

    #[wasm_bindgen_test]
    async fn browser_start_failures_map_dom_errors() {
        for phase in ["rejectGetFileHandle", "rejectCreateWritable"] {
            for name in [
                "NotAllowedError",
                "NotFoundError",
                "TypeMismatchError",
                "OperationError",
            ] {
                let handle =
                    JsValue::from(FakeBrowserDirectoryHandle::default());
                set(&handle, phase, JsValue::from_str(name));
                let storage =
                    LocalStorage::from_directory_handle(handle.clone());
                let error = storage
                    .start_write_file(path())
                    .await
                    .err()
                    .expect("start failure");
                match error {
                    StartWriteFileError::PermissionDenied => {
                        assert_eq!(name, "NotAllowedError")
                    }
                    StartWriteFileError::NotFound => {
                        assert_eq!(name, "NotFoundError")
                    }
                    StartWriteFileError::NotAFile => {
                        assert_eq!(name, "TypeMismatchError")
                    }
                    StartWriteFileError::Failed { message } => {
                        assert_eq!(name, "OperationError");
                        assert_eq!(message, "denied");
                    }
                    error => panic!("unexpected start error: {error:?}"),
                }
                assert_eq!(get(&handle, "writes").as_f64(), Some(0.0));
                assert_eq!(get(&handle, "closes").as_f64(), Some(0.0));
                assert_eq!(get(&handle, "aborts").as_f64(), Some(0.0));
            }
        }
    }

    #[wasm_bindgen_test]
    async fn browser_writes_are_bounded_and_pending_writes_accept_no_extra_input()
     {
        let handle = JsValue::from(FakeBrowserDirectoryHandle::default());
        set(&handle, "holdWrite", JsValue::TRUE);
        let storage = LocalStorage::from_directory_handle(handle.clone());
        let mut session =
            storage.start_write_file(path()).await.expect("start");
        let input = vec![42; WRITE_CHUNK_SIZE * 3];
        assert_eq!(
            session.write(&input).await.expect("first partial write"),
            WRITE_CHUNK_SIZE
        );
        assert_eq!(get(&handle, "writes").as_f64(), Some(1.0));
        assert!(session.write(b"canceled").now_or_never().is_none());
        assert_eq!(get(&handle, "writes").as_f64(), Some(1.0));
        set(&handle, "holdWrite", JsValue::FALSE);
        release(&handle, "releaseWrite");
        assert_eq!(session.write(b"x").await.expect("different next input"), 1);
        session
            .write_all(&input[WRITE_CHUNK_SIZE..])
            .await
            .expect("remaining input");
        session.flush().await.expect("drain promises");
        assert!(get(&handle, "committed").is_null());
        let chunks = Array::from(&get(&handle, "chunks"));
        assert!(
            chunks
                .iter()
                .all(|chunk| Array::from(&chunk).length() as usize
                    <= WRITE_CHUNK_SIZE)
        );
        session.close().await.expect("seal input");
        assert_eq!(get(&handle, "closes").as_f64(), Some(0.0));
        assert!(session.write(b"late").await.is_err());
        session.finish().await.expect("commit");
        let output = Uint8Array::new(&get(&handle, "committed")).to_vec();
        let mut expected = input[..WRITE_CHUNK_SIZE].to_vec();
        expected.push(b'x');
        expected.extend_from_slice(&input[WRITE_CHUNK_SIZE..]);
        assert_eq!(output, expected);
    }

    #[wasm_bindgen_test]
    async fn abort_waits_for_cleanup_and_drop_does_not_close() {
        let handle = JsValue::from(FakeBrowserDirectoryHandle::default());
        set(&handle, "holdAbort", JsValue::TRUE);
        let storage = LocalStorage::from_directory_handle(handle.clone());
        let mut session =
            storage.start_write_file(path()).await.expect("start");
        session.write_all(b"discard").await.expect("write");
        session.flush().await.expect("flush");
        assert!(session.abort().now_or_never().is_none());
        assert!(session.finish().await.is_err());
        assert_eq!(get(&handle, "aborts").as_f64(), Some(1.0));
        release(&handle, "releaseAbort");
        session.abort().await.expect("resume abort");
        session.abort().await.expect("repeat abort");
        assert_eq!(get(&handle, "aborts").as_f64(), Some(1.0));
        assert!(session.write(b"late").await.is_err());
        drop(session);
        let mut dropped =
            storage.start_write_file(path()).await.expect("start");
        dropped.write_all(b"uncommitted").await.expect("write");
        drop(dropped);
        assert_eq!(get(&handle, "closes").as_f64(), Some(0.0));
        assert!(get(&handle, "committed").is_null());
    }

    #[wasm_bindgen_test]
    async fn pending_write_denial_survives_abandoned_abort() {
        for (hold, resume) in
            [("holdWrite", "releaseWrite"), ("holdAbort", "releaseAbort")]
        {
            let handle = JsValue::from(FakeBrowserDirectoryHandle::default());
            let storage = LocalStorage::from_directory_handle(handle.clone());
            let mut session =
                storage.start_write_file(path()).await.expect("start");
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
            assert_eq!(Array::from(&get(&handle, "chunks")).length(), 0);
            assert!(get(&handle, "committed").is_null());
            session.abort().await.expect("repeat completed cleanup");
        }
    }

    #[wasm_bindgen_test]
    async fn pending_write_denial_survives_cleanup_failure() {
        let handle = JsValue::from(FakeBrowserDirectoryHandle::default());
        let storage = LocalStorage::from_directory_handle(handle.clone());
        let mut session =
            storage.start_write_file(path()).await.expect("start");
        set(&handle, "rejectWrite", JsValue::from_str("NotAllowedError"));
        set(&handle, "rejectAbort", JsValue::from_str("OperationError"));
        session.write_all(b"discard").await.expect("accept write");

        assert!(matches!(
            session.abort().await,
            Err(WriteFileError::PermissionDenied)
        ));
        set(&handle, "rejectAbort", JsValue::UNDEFINED);
        session.abort().await.expect("retry failed cleanup");
        assert_eq!(get(&handle, "aborts").as_f64(), Some(2.0));
        assert!(get(&handle, "committed").is_null());
    }

    #[wasm_bindgen_test]
    async fn close_waits_for_pending_output_without_committing() {
        let handle = JsValue::from(FakeBrowserDirectoryHandle::default());
        let storage = LocalStorage::from_directory_handle(handle.clone());
        let mut session =
            storage.start_write_file(path()).await.expect("start");
        set(&handle, "holdWrite", JsValue::TRUE);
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
    async fn empty_file_finishes_without_a_write() {
        let handle = JsValue::from(FakeBrowserDirectoryHandle::default());
        let storage = LocalStorage::from_directory_handle(handle.clone());
        let mut session =
            storage.start_write_file(path()).await.expect("start");
        assert_eq!(session.write(&[]).await.expect("empty write"), 0);
        session.finish().await.expect("finish empty file");
        assert_eq!(get(&handle, "writes").as_f64(), Some(0.0));
        assert_eq!(Array::from(&get(&handle, "committed")).length(), 0);
    }

    #[wasm_bindgen_test]
    async fn synchronous_browser_failures_are_latched_without_committing() {
        let handle = JsValue::from(FakeBrowserDirectoryHandle::default());
        let storage = LocalStorage::from_directory_handle(handle.clone());
        let mut session =
            storage.start_write_file(path()).await.expect("start");
        let writable =
            Function::new_no_args("return { abort: async () => {} }")
                .call0(&JsValue::NULL)
                .expect("malformed writable");
        let mut malformed = WriteSession::new(&storage.file_system, writable);
        assert!(malformed.write_all(b"data").await.is_err());
        assert!(malformed.finish().await.is_err());
        malformed.abort().await.expect("abort malformed writer");
        set(&handle, "rejectClose", JsValue::from_str("OperationError"));
        assert!(session.finish().await.is_err());
        assert!(session.finish().await.is_err());
        session.abort().await.expect("abort failed commit");
        assert_eq!(get(&handle, "closes").as_f64(), Some(1.0));
        assert!(get(&handle, "committed").is_null());
    }
}

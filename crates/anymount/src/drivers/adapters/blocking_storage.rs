use crate::domain::{
    ConnectStorageError, ConnectorObservation, DirEntry, DirStream,
    MountConfig, MountError, ReadDirError, ReadFileAtError, Storage,
    StorageConnector, StoragePath,
};
use futures::{
    Sink, SinkExt, StreamExt, channel::oneshot, io::AsyncWrite,
    stream::FuturesUnordered,
};
use std::{
    io::{self, Write},
    ops::Range,
    pin::Pin,
    sync::{Mutex, mpsc},
    task::{Context, Poll},
    thread::JoinHandle,
};

pub struct BlockingStorage {
    requests: tokio::sync::mpsc::Sender<Request>,
    // Close the request channel before waiting for its worker.
    _worker: StorageWorker,
}

enum StorageWorker {
    Join(Option<JoinHandle<()>>),
    Drain(Mutex<mpsc::Receiver<()>>),
}

impl Drop for StorageWorker {
    fn drop(&mut self) {
        match self {
            Self::Join(worker) => {
                if let Some(worker) = worker.take() {
                    let _ = worker.join();
                }
            }
            Self::Drain(drained) => {
                let _ = drained.get_mut().expect("drain lock").recv();
            }
        }
    }
}

type DirRequest = mpsc::Sender<Option<Result<Box<dyn DirEntry>, ReadDirError>>>;

enum Request {
    ReadDir(
        StoragePath,
        mpsc::Sender<
            Result<
                tokio::sync::mpsc::UnboundedSender<DirRequest>,
                ReadDirError,
            >,
        >,
    ),
    ReadRange(
        StoragePath,
        Range<u64>,
        futures::channel::mpsc::Sender<RangeResponse>,
        tokio::sync::oneshot::Receiver<()>,
    ),
}

async fn handle_request(
    storage: &dyn Storage,
    request: Request,
) -> Option<(DirStream, tokio::sync::mpsc::UnboundedReceiver<DirRequest>)> {
    match request {
        Request::ReadDir(path, reply) => match storage.read_dir(path).await {
            Ok(entries) => {
                let (next, requests) = tokio::sync::mpsc::unbounded_channel();
                if reply.send(Ok(next)).is_ok() {
                    return Some((entries, requests));
                }
            }
            Err(error) => {
                let _ = reply.send(Err(error));
            }
        },
        Request::ReadRange(path, range, sender, cancelled) => {
            let mut writer = ChunkWriter {
                sender,
                remaining: range.end - range.start,
                written: 0,
            };
            let result = tokio::select! {
                biased;
                _ = cancelled => return None,
                result = storage.read_file_at(path, &mut writer, range) => result,
            };
            let result = result.and_then(|count| {
                if count != writer.written {
                    return Err(ReadFileAtError::Unknown {
                        message: "provider reported incorrect byte count"
                            .into(),
                    });
                }
                Ok(count)
            });
            let _ = writer.sender.send(RangeResponse::Done(result)).await;
        }
    }
    None
}

async fn serve_directory(
    mut entries: DirStream,
    mut requests: tokio::sync::mpsc::UnboundedReceiver<DirRequest>,
) {
    while let Some(reply) = requests.recv().await {
        let item = entries.next().await.map(|result| {
            result.and_then(|entry| {
                if entry.size().is_none() || entry.accessed().is_none() {
                    Err(ReadDirError::NotSupported)
                } else {
                    Ok(entry)
                }
            })
        });
        let done = !matches!(item, Some(Ok(_)));
        if reply.send(item).is_err() || done {
            break;
        }
    }
}

async fn serve_connection(
    connector: &dyn StorageConnector,
    mut receiver: tokio::sync::mpsc::Receiver<Request>,
    started: mpsc::SyncSender<Result<(), ConnectStorageError>>,
) {
    let storage = match connector.connect().await {
        Ok(storage) => {
            if started.send(Ok(())).is_err() {
                return;
            }
            storage
        }
        Err(error) => {
            let _ = started.send(Err(error));
            return;
        }
    };
    const MAX_ACTIVE_REQUESTS: usize = 4;
    let mut accepting = true;
    let mut active = FuturesUnordered::new();
    let mut directories = FuturesUnordered::new();
    while accepting || !active.is_empty() {
        tokio::select! {
            Some(directory) = active.next(), if !active.is_empty() => {
                if let Some((entries, requests)) = directory {
                    directories.push(serve_directory(entries, requests));
                }
            }
            _ = directories.next(), if !directories.is_empty() => {}
            request = receiver.recv(), if accepting && active.len() < MAX_ACTIVE_REQUESTS => {
                if let Some(request) = request {
                    active.push(handle_request(storage.as_ref(), request));
                } else {
                    accepting = false;
                }
            }
        }
    }
}

enum RangeResponse {
    Data(Vec<u8>),
    Done(Result<u64, ReadFileAtError>),
}
struct NativeDir {
    requests: tokio::sync::mpsc::UnboundedSender<DirRequest>,
    done: bool,
}

impl Iterator for NativeDir {
    type Item = Result<Box<dyn DirEntry>, ReadDirError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        if tokio::runtime::Handle::try_current().is_ok() {
            self.done = true;
            return Some(Err(ReadDirError::Unavailable {
                message: "native callback cannot block an async runtime".into(),
            }));
        }
        let (reply, response) = mpsc::channel();
        if self.requests.send(reply).is_err() {
            self.done = true;
            return Some(Err(ReadDirError::Unavailable {
                message: "directory worker stopped".into(),
            }));
        }
        match response.recv() {
            Ok(Some(Ok(entry))) => Some(Ok(entry)),
            Ok(item) => {
                self.done = true;
                item
            }
            Err(error) => {
                self.done = true;
                Some(Err(ReadDirError::Unavailable {
                    message: error.to_string(),
                }))
            }
        }
    }
}

struct ChunkWriter {
    sender: futures::channel::mpsc::Sender<RangeResponse>,
    remaining: u64,
    written: u64,
}
impl AsyncWrite for ChunkWriter {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        if bytes.is_empty() {
            return Poll::Ready(Ok(0));
        }
        if self.remaining == 0 {
            return Poll::Ready(Err(io::Error::other(
                "provider wrote outside requested range",
            )));
        }
        match Pin::new(&mut self.sender).poll_ready(cx) {
            Poll::Ready(Ok(())) => {}
            Poll::Ready(Err(_)) => {
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "native callback stopped",
                )));
            }
            Poll::Pending => return Poll::Pending,
        }
        let length = bytes
            .len()
            .min(65536)
            .min(self.remaining.min(usize::MAX as u64) as usize);
        if Pin::new(&mut self.sender)
            .start_send(RangeResponse::Data(bytes[..length].to_vec()))
            .is_err()
        {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "native callback stopped",
            )));
        }
        self.remaining -= length as u64;
        self.written += length as u64;
        Poll::Ready(Ok(length))
    }

    fn poll_flush(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

impl BlockingStorage {
    pub async fn open_mount(
        config: &MountConfig,
        observer: Option<ConnectorObservation>,
    ) -> Result<Self, MountError> {
        let identity = config.name.clone();
        let storage = config.storage.clone();
        tokio::task::spawn_blocking(move || {
            Self::open(move || storage.create_connector(identity), observer)
        })
        .await
        .map_err(|error| MountError::CannotMountAtPath {
            path: config.path.clone(),
            message: error.to_string(),
        })?
        .map_err(MountError::from)
    }

    fn open(
        open: impl FnOnce() -> Box<dyn StorageConnector> + Send + 'static,
        observer: Option<ConnectorObservation>,
    ) -> Result<Self, ConnectStorageError> {
        let (requests, receiver) = tokio::sync::mpsc::channel(16);
        let (started, ready) = mpsc::sync_channel(1);
        let (drained, drain) = observer.is_some().then(mpsc::channel).unzip();
        let worker = std::thread::Builder::new()
            .name("anymount-storage".to_owned())
            .spawn(move || {
                let runtime =
                    match tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    {
                        Ok(runtime) => runtime,
                        Err(error) => {
                            let _ = started.send(Err(
                                ConnectStorageError::Failed {
                                    kind: "native",
                                    message: error.to_string(),
                                },
                            ));
                            return;
                        }
                    };
                let local = tokio::task::LocalSet::new();
                local.block_on(&runtime, async move {
                    let connector = open();
                    let connector = connector.as_ref();
                    let Some(observer) = observer else {
                        serve_connection(connector, receiver, started).await;
                        if let Some(auth) = connector.authorization() {
                            auth.settle_renewal().await;
                        }
                        return;
                    };
                    let (stop, stopped) = oneshot::channel();
                    tokio::join!(
                        biased;
                        observer.observe_with_timer(connector, stopped, |duration| {
                            Box::pin(tokio::time::sleep(duration))
                        }),
                        async move {
                            serve_connection(connector, receiver, started).await;
                            let _ = stop.send(());
                            // The observer may keep the worker alive for retries.
                            drop(drained);
                        },
                    );
                });
            })
            .map_err(|error| ConnectStorageError::Failed {
                kind: "native",
                message: error.to_string(),
            })?;
        ready.recv().map_err(|error| ConnectStorageError::Failed {
            kind: "native",
            message: error.to_string(),
        })??;
        Ok(Self {
            requests,
            _worker: if let Some(drain) = drain {
                StorageWorker::Drain(Mutex::new(drain))
            } else {
                StorageWorker::Join(Some(worker))
            },
        })
    }

    #[cfg(test)]
    pub fn from_factory<T: Storage + 'static>(
        factory: impl FnOnce() -> T + Send + 'static,
    ) -> Result<Self, ConnectStorageError> {
        use crate::test_utils::mocks::LocalTaskStorageConnector;

        Self::open(
            move || Box::new(LocalTaskStorageConnector::new(factory())),
            None,
        )
    }

    pub fn read_dir(
        &self,
        path: StoragePath,
    ) -> Result<
        Box<dyn Iterator<Item = Result<Box<dyn DirEntry>, ReadDirError>>>,
        ReadDirError,
    > {
        if tokio::runtime::Handle::try_current().is_ok() {
            return Err(ReadDirError::Unavailable {
                message: "native callback cannot block an async runtime".into(),
            });
        }
        let (reply, response) = mpsc::channel();
        self.requests
            .blocking_send(Request::ReadDir(path, reply))
            .map_err(|error| ReadDirError::Unavailable {
                message: error.to_string(),
            })?;
        let requests =
            response
                .recv()
                .map_err(|error| ReadDirError::Unavailable {
                    message: error.to_string(),
                })??;
        Ok(Box::new(NativeDir {
            requests,
            done: false,
        }))
    }
    /// Copies a range into a synchronous native callback sink.
    ///
    /// The async provider runs on its owned worker. Source bytes are appended
    /// sequentially without flushing the caller's sink.
    ///
    /// # Errors
    ///
    /// Returns provider, sink, or incomplete-range errors. Blocking an async
    /// runtime is rejected.
    pub fn read_file_at(
        &self,
        path: StoragePath,
        writer: &mut dyn Write,
        range: Range<u64>,
    ) -> Result<(), ReadFileAtError> {
        if tokio::runtime::Handle::try_current().is_ok() {
            return Err(ReadFileAtError::Unavailable {
                message: "native callback cannot block an async runtime".into(),
            });
        }
        if range.start > range.end {
            return Err(ReadFileAtError::RangeNotSatisfiable);
        }
        if range.is_empty() {
            return Ok(());
        }
        let length = range.end - range.start;
        let (reply, mut response) = futures::channel::mpsc::channel(1);
        let (_cancel, cancelled) = tokio::sync::oneshot::channel();
        self.requests
            .blocking_send(Request::ReadRange(path, range, reply, cancelled))
            .map_err(|error| ReadFileAtError::Unavailable {
                message: error.to_string(),
            })?;
        let mut written = 0u64;
        loop {
            match futures::executor::block_on(response.next()) {
                Some(RangeResponse::Data(bytes)) => {
                    writer.write_all(&bytes).map_err(ReadFileAtError::Write)?;
                    written += bytes.len() as u64;
                }
                Some(RangeResponse::Done(result)) => {
                    let count = result?;
                    if count != written {
                        return Err(ReadFileAtError::Unknown {
                            message: "provider reported incorrect byte count"
                                .into(),
                        });
                    }
                    return if count == length {
                        Ok(())
                    } else {
                        Err(ReadFileAtError::RangeNotSatisfiable)
                    };
                }
                None => {
                    return Err(ReadFileAtError::Unavailable {
                        message: "range worker stopped".into(),
                    });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::mocks::{
        GatedDropStorage, GatedReadStorage, LocalTaskStorageConnector,
        MockStorage, ObserveConnector, SettledCredentialsConnector,
        TestDirEntry,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use std::time::Duration;
    use std::time::SystemTime;

    #[test]
    fn dropping_an_unobserved_worker_settles_renewal() {
        let settled = Arc::new(AtomicBool::new(false));
        let worker_state = Arc::clone(&settled);
        let storage = BlockingStorage::open(
            move || Box::new(SettledCredentialsConnector::new(worker_state)),
            None,
        )
        .expect("start worker");

        assert!(!settled.load(Ordering::Relaxed));
        drop(storage);
        assert!(settled.load(Ordering::Relaxed));
    }

    #[test]
    fn drop_drains_storage_without_waiting_for_the_observer() {
        let (entered, entered_rx) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        let dropped = Arc::new(AtomicBool::new(false));
        let worker_dropped = Arc::clone(&dropped);
        let observer_dropped = Arc::clone(&dropped);
        let (report, stopped) = mpsc::channel();
        let (resume, pending) = oneshot::channel();
        let (observer_done, completed) = mpsc::channel();
        let observer = ConnectorObservation::new(ObserveConnector::new(
            move |stop: oneshot::Receiver<()>| async move {
                stop.await.expect("stop observer");
                report
                    .send(observer_dropped.load(Ordering::SeqCst))
                    .expect("report stop");
                pending.await.expect("resume observer");
                observer_done.send(()).expect("report completion");
            },
        ));
        let storage = BlockingStorage::open(
            move || {
                Box::new(LocalTaskStorageConnector::new(GatedDropStorage {
                    entered,
                    release: release_rx,
                    dropped: worker_dropped,
                }))
            },
            Some(observer),
        )
        .expect("create worker");

        let (finished, finished_rx) = mpsc::channel();
        let drop_thread = std::thread::spawn(move || {
            drop(storage);
            let _ = finished.send(dropped.load(Ordering::SeqCst));
        });

        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("worker enters storage destructor");
        let early = finished_rx.recv_timeout(Duration::from_millis(100));
        release.send(()).expect("release storage destructor");
        assert!(matches!(early, Err(mpsc::RecvTimeoutError::Timeout)));
        let drained = finished_rx.recv_timeout(Duration::from_secs(5));
        assert!(
            stopped
                .recv_timeout(Duration::from_secs(5))
                .expect("observer sees stop after storage drop")
        );
        resume
            .send(())
            .expect("observer still pending after storage drop");
        assert!(
            drained
                .expect("storage drop finishes without joining the observer")
        );
        completed
            .recv_timeout(Duration::from_secs(5))
            .expect("observer finishes on its worker");
        drop_thread.join().expect("join drop thread");
    }

    #[test]
    fn chunk_writer_applies_backpressure_and_detects_cancellation() {
        let (sender, mut receiver) = futures::channel::mpsc::channel(1);
        let mut writer = ChunkWriter {
            sender,
            remaining: 3 * 65536,
            written: 0,
        };
        let waker = futures::task::noop_waker();
        let mut context = Context::from_waker(&waker);
        let bytes = vec![1; 3 * 65536];
        assert!(matches!(
            Pin::new(&mut writer).poll_write(&mut context, &bytes),
            Poll::Ready(Ok(65536))
        ));
        assert!(matches!(
            Pin::new(&mut writer).poll_write(&mut context, &bytes[65536..]),
            Poll::Ready(Ok(65536))
        ));
        assert!(matches!(
            Pin::new(&mut writer).poll_write(&mut context, &bytes[131072..]),
            Poll::Pending
        ));
        assert!(matches!(
            futures::executor::block_on(receiver.next()),
            Some(RangeResponse::Data(chunk)) if chunk.len() == 65536
        ));
        drop(receiver);
        assert!(matches!(
            Pin::new(&mut writer).poll_write(&mut context, &bytes[131072..]),
            Poll::Ready(Err(error)) if error.kind() == io::ErrorKind::BrokenPipe
        ));
    }

    #[test]
    fn preserves_disconnected_errors() {
        let storage = BlockingStorage::from_factory(|| {
            let mut storage = MockStorage::new();
            storage
                .expect_read_dir()
                .returning(|_| Err(ReadDirError::Disconnected));
            storage
        })
        .expect("create worker");
        assert!(matches!(
            storage.read_dir(StoragePath::root()),
            Err(ReadDirError::Disconnected)
        ));

        let (requests, mut receiver) = tokio::sync::mpsc::channel(1);
        let worker = std::thread::spawn(move || {
            if let Some(Request::ReadRange(_, _, mut reply, _)) =
                receiver.blocking_recv()
            {
                let _ = futures::executor::block_on(reply.send(
                    RangeResponse::Done(Err(ReadFileAtError::Disconnected)),
                ));
            }
        });
        let storage = BlockingStorage {
            requests,
            _worker: StorageWorker::Join(None),
        };
        let mut writer = Vec::new();
        assert!(matches!(
            storage.read_file_at(StoragePath::root(), &mut writer, 0..1),
            Err(ReadFileAtError::Disconnected)
        ));
        worker.join().expect("join worker");
    }

    #[test]
    fn preserves_range_and_writer_errors() {
        for error in [
            ReadFileAtError::RangeNotSatisfiable,
            ReadFileAtError::Write(io::Error::other("write failed")),
        ] {
            let expected = std::mem::discriminant(&error);
            let (requests, mut receiver) = tokio::sync::mpsc::channel(1);
            let worker = std::thread::spawn(move || {
                if let Some(Request::ReadRange(_, _, mut reply, _)) =
                    receiver.blocking_recv()
                {
                    futures::executor::block_on(async {
                        reply
                            .send(RangeResponse::Data(vec![42]))
                            .await
                            .expect("send data");
                        reply
                            .send(RangeResponse::Done(Err(error)))
                            .await
                            .expect("send error");
                    });
                }
            });
            let storage = BlockingStorage {
                requests,
                _worker: StorageWorker::Join(None),
            };
            let mut writer = Vec::new();
            let result =
                storage.read_file_at(StoragePath::root(), &mut writer, 0..1);
            assert_eq!(
                std::mem::discriminant(&result.expect_err("read error")),
                expected
            );
            assert_eq!(writer, [42]);
            worker.join().expect("join worker");
        }
    }

    #[test]
    fn callback_writes_ranges_at_the_current_sink_position() {
        let (requests, mut receiver) = tokio::sync::mpsc::channel(1);
        let worker = std::thread::spawn(move || {
            if let Some(Request::ReadRange(_, range, mut reply, _)) =
                receiver.blocking_recv()
            {
                assert_eq!(range, 10..13);
                futures::executor::block_on(async {
                    reply
                        .send(RangeResponse::Data(vec![1, 2, 3]))
                        .await
                        .expect("send data");
                    reply
                        .send(RangeResponse::Done(Ok(3)))
                        .await
                        .expect("send result");
                });
            }
        });
        let storage = BlockingStorage {
            requests,
            _worker: StorageWorker::Join(None),
        };
        let mut writer = io::Cursor::new(vec![9, 9]);
        writer.set_position(1);
        storage
            .read_file_at(StoragePath::root(), &mut writer, 10..13)
            .expect("read range");
        assert_eq!(writer.position(), 4);
        assert_eq!(writer.into_inner(), [9, 1, 2, 3]);
        worker.join().expect("join worker");
    }

    #[test]
    fn callback_reports_write_zero_after_a_partial_write() {
        let (reader, finished) = mpsc::channel();
        let release = Arc::new(tokio::sync::Notify::new());
        let signal = Arc::clone(&release);
        let storage = BlockingStorage::from_factory(move || {
            GatedReadStorage::new(reader, signal)
        })
        .expect("create worker");
        let mut buffer = [0; 2];
        let mut writer = io::Cursor::new(buffer.as_mut_slice());
        let error = storage
            .read_file_at(StoragePath::root(), &mut writer, 10..13)
            .expect_err("bounded sink fills up");
        let ReadFileAtError::Write(error) = error else {
            panic!("expected sink I/O error")
        };
        assert_eq!(error.kind(), io::ErrorKind::WriteZero);
        assert_eq!(buffer, [1, 2]);
        let cancelled = finished.recv_timeout(Duration::from_secs(2));
        release.notify_one();
        assert!(matches!(
            cancelled,
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));
    }

    #[test]
    fn pending_range_does_not_hold_up_directory_requests() {
        let (reader, _finished) = mpsc::channel();
        let release = Arc::new(tokio::sync::Notify::new());
        let signal = Arc::clone(&release);
        let storage = BlockingStorage::from_factory(move || {
            GatedReadStorage::new(reader, signal)
        })
        .expect("create worker");
        let (send_range, mut range) = futures::channel::mpsc::channel(1);
        let (_cancel, cancelled) = tokio::sync::oneshot::channel();
        storage
            .requests
            .blocking_send(Request::ReadRange(
                StoragePath::root(),
                0..3,
                send_range,
                cancelled,
            ))
            .expect("start range");
        assert!(matches!(
            futures::executor::block_on(range.next()),
            Some(RangeResponse::Data(bytes)) if bytes == [1, 2, 3]
        ));

        let (send_dir, directory) = mpsc::channel();
        storage
            .requests
            .blocking_send(Request::ReadDir(StoragePath::root(), send_dir))
            .expect("start directory");
        let result = directory.recv_timeout(Duration::from_secs(2));
        release.notify_one();
        assert!(matches!(result, Ok(Ok(_))));
    }

    #[test]
    fn worker_drives_background_tasks_between_requests() {
        let finished = Arc::new(AtomicBool::new(false));
        let flag = finished.clone();
        let storage = BlockingStorage::from_factory(move || {
            let mut storage = MockStorage::new();
            storage.expect_read_dir().returning(move |_| {
                let flag = flag.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    flag.store(true, Ordering::SeqCst);
                });
                Ok(Vec::new())
            });
            storage
        })
        .expect("create worker");
        let _ = storage
            .read_dir(StoragePath::root())
            .expect("read directory");
        std::thread::sleep(Duration::from_millis(100));
        assert!(finished.load(Ordering::SeqCst));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn callback_rejects_blocking_the_runtime() {
        let storage = tokio::task::spawn_blocking(|| {
            BlockingStorage::from_factory(MockStorage::new)
                .expect("create worker")
        })
        .await
        .expect("join startup");
        assert!(matches!(
            storage.read_dir(StoragePath::root()),
            Err(ReadDirError::Unavailable { .. })
        ));
    }

    #[test]
    fn worker_owns_non_send_state() {
        let storage = BlockingStorage::from_factory(|| {
            let counter = std::rc::Rc::new(std::cell::Cell::new(0));
            let mut storage = MockStorage::new();
            storage.expect_read_dir().returning_st(move |_| {
                counter.set(counter.get() + 1);
                Ok(vec![Box::new(TestDirEntry {
                    name: counter.get().to_string(),
                    is_directory: false,
                    size: Some(0),
                    accessed: Some(SystemTime::UNIX_EPOCH),
                })])
            });
            storage
        })
        .expect("create worker");
        let first = storage
            .read_dir(StoragePath::root())
            .expect("first request")
            .next()
            .expect("first entry")
            .expect("entry succeeds");
        let second = storage
            .read_dir(StoragePath::root())
            .expect("second request")
            .next()
            .expect("second entry")
            .expect("entry succeeds");
        assert_eq!(first.file_name(), "1");
        assert_eq!(second.file_name(), "2");
    }

    #[test]
    fn rejects_entries_with_missing_metadata() {
        for (size, accessed) in
            [(None, Some(SystemTime::UNIX_EPOCH)), (Some(1), None)]
        {
            let storage = BlockingStorage::from_factory(move || {
                let mut storage = MockStorage::new();
                storage.expect_read_dir().returning(move |_| {
                    Ok(vec![Box::new(TestDirEntry {
                        name: "note".into(),
                        is_directory: false,
                        size,
                        accessed,
                    })])
                });
                storage
            })
            .expect("create worker");
            assert!(matches!(
                storage
                    .read_dir(StoragePath::root())
                    .expect("open directory")
                    .next(),
                Some(Err(ReadDirError::NotSupported))
            ));
        }
    }

    #[test]
    fn worker_serves_requests_from_a_local_connector() {
        let worker = BlockingStorage::open(
            || {
                let mut storage = MockStorage::new();
                storage.expect_read_dir().returning(|_| {
                    Ok(vec![Box::new(TestDirEntry {
                        name: "worker-local".into(),
                        is_directory: false,
                        size: Some(0),
                        accessed: Some(SystemTime::UNIX_EPOCH),
                    })])
                });
                Box::new(LocalTaskStorageConnector::new(storage))
            },
            None,
        )
        .expect("open worker-local storage");
        let mut entries =
            worker.read_dir(StoragePath::root()).expect("list root");
        assert_eq!(
            entries.next().unwrap().unwrap().file_name(),
            "worker-local"
        );
    }
    #[tokio::test]
    async fn reports_initialization_failure() {
        let storage = toml::from_str(
            "type = \"cannot-connect\"\nerror_message = \"unavailable\"",
        )
        .expect("test config");
        let mount = MountConfig {
            name: "test".into(),
            path: "/tmp/test".into(),
            storage,
        };
        let (report, stopped) = oneshot::channel();
        let observer = ConnectorObservation::new(ObserveConnector::new(
            move |stop: oneshot::Receiver<()>| async move {
                stop.await.expect("stop observer");
                report.send(()).expect("report stop");
            },
        ));
        let result = BlockingStorage::open_mount(&mount, Some(observer)).await;
        assert!(matches!(
            result,
            Err(MountError::CannotConnectStorage(ConnectStorageError::Failed { message, .. })) if message == "unavailable"
        ));
        tokio::time::timeout(Duration::from_secs(5), stopped)
            .await
            .expect("observer stops after connection failure")
            .expect("observer reports stop");
    }
}

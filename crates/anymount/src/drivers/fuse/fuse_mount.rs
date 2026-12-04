use crate::domain::{
    ConnectMountError, DisconnectMountError, Mount, UnregisterMountError,
};
use async_trait::async_trait;
use futures::channel::oneshot;
use parking_lot::Mutex;
use std::path::{Path, PathBuf};
use std::sync::Arc;

type Shutdown = Box<dyn FnOnce() -> std::io::Result<()> + Send>;
type ShutdownResult = Result<(), String>;

struct SessionState {
    shutdown: Option<Shutdown>,
    started: bool,
    result: Option<ShutdownResult>,
    waiters: Vec<oneshot::Sender<ShutdownResult>>,
}

fn run_shutdown(session: Arc<Mutex<SessionState>>) {
    let shutdown = session.lock().shutdown.take();
    let result = match shutdown {
        Some(shutdown) => {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(shutdown))
                .map_err(|_| "FUSE shutdown worker panicked".to_owned())
                .and_then(|result| result.map_err(|error| error.to_string()))
        }
        None => Err("FUSE shutdown worker lost its session".to_owned()),
    };
    if let Err(error) = &result {
        tracing::warn!(%error, "FUSE cleanup is unconfirmed");
    }
    let waiters = {
        let mut state = session.lock();
        state.result = Some(result.clone());
        std::mem::take(&mut state.waiters)
    };
    for waiter in waiters {
        let _ = waiter.send(result.clone());
    }
}

pub struct FuseMount {
    name: String,
    path: PathBuf,
    session: Arc<Mutex<SessionState>>,
}

impl FuseMount {
    pub fn new(
        name: String,
        path: PathBuf,
        session: fuser::BackgroundSession,
    ) -> Self {
        Self::with_shutdown(
            name,
            path,
            Box::new(move || session.umount_and_join()),
        )
    }

    fn with_shutdown(name: String, path: PathBuf, shutdown: Shutdown) -> Self {
        Self {
            name,
            path,
            session: Arc::new(Mutex::new(SessionState {
                shutdown: Some(shutdown),
                started: false,
                result: None,
                waiters: Vec::new(),
            })),
        }
    }

    fn start_shutdown(&self) -> oneshot::Receiver<ShutdownResult> {
        self.start_shutdown_with(|session| {
            std::thread::Builder::new()
                .name("fuse-shutdown".to_owned())
                .spawn(move || run_shutdown(session))
                .map(|_| ())
        })
    }

    fn start_shutdown_with(
        &self,
        spawn: impl FnOnce(Arc<Mutex<SessionState>>) -> std::io::Result<()>,
    ) -> oneshot::Receiver<ShutdownResult> {
        let (sender, receiver) = oneshot::channel();
        let ready = {
            let mut state = self.session.lock();
            if !state.started
                || (state.result.is_some() && state.shutdown.is_some())
            {
                state.started = true;
                state.result = None;
                if let Err(error) = spawn(Arc::clone(&self.session)) {
                    tracing::warn!(%error, "FUSE cleanup is unconfirmed");
                    state.result = Some(Err(format!(
                        "could not start FUSE shutdown worker: {error}"
                    )));
                }
            }
            if let Some(result) = &state.result {
                Some((sender, result.clone()))
            } else {
                state.waiters.retain(|waiter| !waiter.is_canceled());
                state.waiters.push(sender);
                None
            }
        };
        if let Some((sender, result)) = ready {
            let _ = sender.send(result);
        }
        receiver
    }
}

impl Drop for FuseMount {
    fn drop(&mut self) {
        drop(self.start_shutdown());
        let shutdown = {
            let mut state = self.session.lock();
            if state.result.is_some() {
                state.shutdown.take()
            } else {
                None
            }
        };
        // Rare thread creation failures force synchronous fuser drop cleanup.
        drop(shutdown);
    }
}

#[async_trait(?Send)]
impl Mount for FuseMount {
    fn name(&self) -> &str {
        &self.name
    }

    fn root(&self) -> &Path {
        &self.path
    }

    fn is_connected(&self) -> bool {
        !matches!(self.session.lock().result.as_ref(), Some(Ok(())))
    }

    async fn connect(&self) -> Result<(), ConnectMountError> {
        if !self.session.lock().started {
            Ok(())
        } else {
            Err(ConnectMountError {
                path: self.path.clone(),
                message:
                    "a stopping or unmounted FUSE session cannot be reconnected"
                        .to_owned(),
            })
        }
    }

    async fn disconnect(&self) -> Result<(), DisconnectMountError> {
        self.start_shutdown()
            .await
            .unwrap_or_else(|_| Err("FUSE cleanup is unconfirmed".to_owned()))
            .map_err(|message| DisconnectMountError {
                path: self.path.clone(),
                message: format!("FUSE cleanup is unconfirmed: {message}"),
            })
    }

    async fn unregister(&self) -> Result<(), UnregisterMountError> {
        self.disconnect()
            .await
            .map_err(|error| UnregisterMountError {
                path: error.path,
                message: error.message,
            })?;
        std::fs::remove_dir(&self.path).map_err(|source| {
            UnregisterMountError {
                path: self.path.clone(),
                message: source.to_string(),
            }
        })?;
        Ok(())
    }
}

impl std::fmt::Debug for FuseMount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FuseMount")
            .field("name", &self.name)
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::{executor::block_on, task::noop_waker};
    use std::sync::mpsc;
    use std::task::{Context, Poll};
    use std::time::Duration;

    #[test]
    fn failed_worker_launch_keeps_shutdown_for_retry() {
        let (called, called_rx) = mpsc::channel();
        let mount = FuseMount::with_shutdown(
            "test".to_owned(),
            PathBuf::from("mount"),
            Box::new(move || {
                let _ = called.send(());
                Ok(())
            }),
        );
        assert!(block_on(mount.connect()).is_ok());
        let result = block_on(mount.start_shutdown_with(|_| {
            Err(std::io::Error::other("thread creation failed"))
        }))
        .expect("shutdown result");
        assert!(
            result
                .expect_err("launch fails")
                .contains("thread creation failed")
        );
        assert!(matches!(
            called_rx.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
        assert!(block_on(mount.connect()).is_err());
        block_on(mount.disconnect()).expect("retry starts shutdown");
        called_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("shutdown ran");
        assert!(block_on(mount.connect()).is_err());
    }

    #[test]
    fn canceled_disconnect_shares_the_result_and_keeps_state_responsive() {
        for fail in [false, true] {
            let directory = tempfile::tempdir().expect("temporary directory");
            let path = directory.path().join("mount");
            std::fs::create_dir(&path).expect("mount directory");
            let (entered, entered_rx) = mpsc::channel();
            let (release, release_rx) = mpsc::channel();
            let mount = Arc::new(FuseMount::with_shutdown(
                "test".to_owned(),
                path.clone(),
                Box::new(move || {
                    let _ = entered.send(());
                    let _ = release_rx.recv();
                    if fail {
                        Err(std::io::Error::other("unmount failed"))
                    } else {
                        Ok(())
                    }
                }),
            ));
            assert!(block_on(mount.connect()).is_ok());
            let mut first = mount.disconnect();
            let waker = noop_waker();
            let mut context = Context::from_waker(&waker);
            assert!(matches!(first.as_mut().poll(&mut context), Poll::Pending));
            entered_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("shutdown started");
            assert!(block_on(mount.connect()).is_err());
            drop(first);
            let (status, status_rx) = mpsc::channel();
            let status_mount = Arc::clone(&mount);
            std::thread::spawn(move || {
                let _ = status.send(status_mount.is_connected());
            });
            let status_result = status_rx.recv_timeout(Duration::from_secs(1));
            assert!(status_result.expect("is_connected must not block"));
            assert_eq!(mount.session.lock().waiters.len(), 1);
            let mut second = mount.disconnect();
            assert!(matches!(
                second.as_mut().poll(&mut context),
                Poll::Pending
            ));
            assert_eq!(mount.session.lock().waiters.len(), 1);
            let mut third = mount.disconnect();
            assert!(matches!(third.as_mut().poll(&mut context), Poll::Pending));
            assert_eq!(mount.session.lock().waiters.len(), 2);
            release.send(()).expect("release shutdown");
            let result = block_on(second);
            assert_eq!(result.is_err(), fail);
            assert_eq!(block_on(third).is_err(), fail);
            assert_eq!(mount.is_connected(), fail);
            assert!(block_on(mount.connect()).is_err());
            if fail {
                assert!(
                    result
                        .expect_err("shutdown fails")
                        .message
                        .contains("unmount failed")
                );
                assert!(
                    block_on(mount.disconnect())
                        .expect_err("failure is sticky")
                        .message
                        .contains("unmount failed")
                );
                assert!(block_on(mount.unregister()).is_err());
                assert!(path.exists());
            } else {
                block_on(mount.unregister())
                    .expect("unregister after shutdown");
                assert!(!path.exists());
            }
        }
    }

    #[test]
    fn drop_does_not_wait_for_shutdown() {
        let (entered, entered_rx) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        let (dropped, dropped_rx) = mpsc::channel();
        let mount = FuseMount::with_shutdown(
            "test".to_owned(),
            PathBuf::from("mount"),
            Box::new(move || {
                let _ = entered.send(());
                let _ = release_rx.recv();
                Ok(())
            }),
        );
        std::thread::spawn(move || {
            drop(mount);
            let _ = dropped.send(());
        });
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("shutdown started");
        let result = dropped_rx.recv_timeout(Duration::from_secs(1));
        release.send(()).expect("release shutdown");
        result.expect("drop must not wait for shutdown");
    }
}

use std::sync::{
    mpsc::{Receiver, Sender},
    Arc, Weak,
};

use windows::Win32::Storage::CloudFilters::{
    CfDisconnectSyncRoot, CF_CONNECTION_KEY,
};

use crate::filter::{Callbacks, RawConnectionKey};

/// A handle to the current session for a given sync root.
///
/// [Connection] will disconnect when dropped. Note that this
/// does **NOT** mean the sync root will be unregistered. To do so, call
/// [SyncRootId::unregister][crate::root::SyncRootId::unregister].
#[derive(Debug)]
pub struct Connection<F> {
    connection_key: RawConnectionKey,
    connected: bool,

    cancel_token: Sender<()>,
    watcher_result: Receiver<windows::core::Result<windows::core::Result<()>>>,
    watcher_error: Option<windows::core::Error>,
    watcher_outcome: Option<windows::core::Result<()>>,

    _callbacks: Callbacks,
    filter: Arc<F>,
    context: Option<Box<Weak<F>>>,
}

// this struct could house many more windows api functions, although they all seem to do nothing
// according to the threads on microsoft q&a
impl<T> Connection<T> {
    pub(crate) fn new(
        connection_key: RawConnectionKey,
        cancel_token: Sender<()>,
        watcher_result: Receiver<
            windows::core::Result<windows::core::Result<()>>,
        >,
        callbacks: Callbacks,
        filter: Arc<T>,
        context: Box<Weak<T>>,
    ) -> Self {
        Self {
            connection_key,
            connected: true,
            cancel_token,
            watcher_result,
            watcher_error: None,
            watcher_outcome: None,
            _callbacks: callbacks,
            filter,
            context: Some(context),
        }
    }

    /// A raw connection key used to identify the connection.
    pub fn connection_key(&self) -> RawConnectionKey {
        self.connection_key
    }

    /// A reference to the inner [SyncFilter][crate::filter::SyncFilter] struct.
    pub fn filter(&self) -> &T {
        &self.filter
    }

    /// Disconnects the sync root, retaining the connection on failure.
    pub fn disconnect(&mut self) -> windows::core::Result<()> {
        let key = self.connection_key;
        disconnect_once(&mut self.connected, || {
            // SAFETY: The key belongs to this live connection.
            unsafe { CfDisconnectSyncRoot(CF_CONNECTION_KEY(key)) }
        })?;
        if self.watcher_outcome.is_none() {
            let _ = self.cancel_token.send(());
            let message = if self.watcher_error.is_some() {
                match self.watcher_result.try_recv() {
                    Ok(message) => Some(message),
                    Err(std::sync::mpsc::TryRecvError::Empty) => None,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        Some(Ok(Err(windows::core::Error::new(
                            windows::Win32::Foundation::ERROR_GEN_FAILURE
                                .to_hresult(),
                            "root watcher stopped without reporting its result",
                        ))))
                    }
                }
            } else {
                Some(self.watcher_result.recv().unwrap_or_else(|_| {
                    Ok(Err(windows::core::Error::new(
                        windows::Win32::Foundation::ERROR_GEN_FAILURE
                            .to_hresult(),
                        "root watcher stopped without reporting its result",
                    )))
                }))
            };
            match message {
                Some(Ok(result)) => self.watcher_outcome = Some(result),
                Some(Err(error)) => self.watcher_error = Some(error),
                None => {}
            }
        }
        self.watcher_outcome.as_ref().cloned().unwrap_or_else(|| {
            Err(self.watcher_error.as_ref().unwrap().clone())
        })
    }
}

impl<T> Drop for Connection<T> {
    fn drop(&mut self) {
        if let Err(e) = self.disconnect() {
            log::error!("failed to disconnect sync root: {:?}", e);
            if self.connected {
                if let Some(context) = self.context.take() {
                    Box::leak(context);
                }
            }
        }

        _ = self.cancel_token.send(());
    }
}

fn disconnect_once(
    connected: &mut bool,
    disconnect: impl FnOnce() -> windows::core::Result<()>,
) -> windows::core::Result<()> {
    if *connected {
        disconnect()?;
        *connected = false;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::sync::mpsc;
    use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_GEN_FAILURE};

    #[test]
    fn disconnect_retries_after_early_watcher_error() {
        for terminal in [
            Ok(()),
            Err(windows::core::Error::from(ERROR_GEN_FAILURE.to_hresult())),
        ] {
            let (cancel_tx, _cancel_rx) = mpsc::channel();
            let (result_tx, result_rx) = mpsc::channel();
            let (finish_tx, finish_rx) = mpsc::channel();
            let (sent_tx, sent_rx) = mpsc::channel();
            let expected = terminal.as_ref().err().map(|error| error.code());
            std::thread::spawn(move || {
                result_tx
                    .send(Err(windows::core::Error::from(
                        ERROR_ACCESS_DENIED.to_hresult(),
                    )))
                    .unwrap();
                finish_rx.recv().unwrap();
                result_tx.send(Ok(terminal)).unwrap();
                sent_tx.send(()).unwrap();
            });
            let filter = Arc::new(());
            let mut connection = Connection {
                connection_key: 0,
                connected: false,
                cancel_token: cancel_tx,
                watcher_result: result_rx,
                watcher_error: None,
                watcher_outcome: None,
                _callbacks: [Default::default(); 14],
                context: Some(Box::new(Arc::downgrade(&filter))),
                filter,
            };
            assert_eq!(
                connection.disconnect().unwrap_err().code(),
                ERROR_ACCESS_DENIED.to_hresult()
            );
            assert_eq!(
                connection.disconnect().unwrap_err().code(),
                ERROR_ACCESS_DENIED.to_hresult()
            );
            finish_tx.send(()).unwrap();
            sent_rx.recv().unwrap();
            assert_eq!(
                connection.disconnect().err().map(|error| error.code()),
                expected
            );
            assert_eq!(
                connection.disconnect().err().map(|error| error.code()),
                expected
            );
        }
    }

    #[test]
    fn failed_disconnect_can_be_retried_without_repeating_success() {
        let mut connected = true;
        let calls = Cell::new(0);
        let error = disconnect_once(&mut connected, || {
            calls.set(calls.get() + 1);
            Err(windows::core::Error::from_win32())
        });
        assert!(error.is_err());
        assert!(connected);
        disconnect_once(&mut connected, || {
            calls.set(calls.get() + 1);
            Ok(())
        })
        .expect("retry succeeds");
        assert!(!connected);
        disconnect_once(&mut connected, || {
            calls.set(calls.get() + 1);
            Ok(())
        })
        .expect("already disconnected");
        assert_eq!(calls.get(), 2);
    }
}

use std::{
    cell::Cell,
    future::poll_fn,
    path::{Path, PathBuf},
    rc::Rc,
    task::{Poll, Waker},
};

use anymount::domain::{
    ConnectMountError, DisconnectMountError, Mount, UnregisterMountError,
};
use async_trait::async_trait;

#[derive(Default)]
pub struct MockMountState {
    ready: Cell<bool>,
    disconnect_waker: Cell<Option<Waker>>,
    pub failure: Cell<Option<&'static str>>,
    pub disconnects: Cell<usize>,
    pub drops: Cell<usize>,
    pub connected: Cell<bool>,
}

impl MockMountState {
    pub fn allow_disconnect(&self) {
        self.ready.set(true);
        if let Some(waker) = self.disconnect_waker.take() {
            waker.wake();
        }
    }
}

pub struct MockMount {
    name: String,
    root: PathBuf,
    state: Rc<MockMountState>,
}

impl MockMount {
    pub fn new(
        name: impl Into<String>,
        root: impl Into<PathBuf>,
    ) -> (Self, Rc<MockMountState>) {
        let state = Rc::new(MockMountState::default());
        let mount = Self {
            name: name.into(),
            root: root.into(),
            state: Rc::clone(&state),
        };
        (mount, state)
    }
}

impl Drop for MockMount {
    fn drop(&mut self) {
        self.state.drops.set(self.state.drops.get() + 1);
    }
}

#[async_trait(?Send)]
impl Mount for MockMount {
    fn name(&self) -> &str {
        &self.name
    }

    fn root(&self) -> &Path {
        &self.root
    }

    fn is_connected(&self) -> bool {
        self.state.connected.get()
    }

    async fn connect(&self) -> Result<(), ConnectMountError> {
        self.state.connected.set(true);
        Ok(())
    }

    async fn disconnect(&self) -> Result<(), DisconnectMountError> {
        self.state.disconnects.set(self.state.disconnects.get() + 1);
        poll_fn(|cx| {
            if self.state.ready.get() {
                Poll::Ready(())
            } else {
                self.state.disconnect_waker.set(Some(cx.waker().clone()));
                Poll::Pending
            }
        })
        .await;
        if let Some(message) = self.state.failure.get() {
            return Err(DisconnectMountError {
                path: self.root.clone(),
                message: message.to_owned(),
            });
        }
        self.state.connected.set(false);
        Ok(())
    }

    async fn unregister(&self) -> Result<(), UnregisterMountError> {
        self.disconnect()
            .await
            .map_err(|error| UnregisterMountError {
                path: error.path,
                message: error.message,
            })
    }
}

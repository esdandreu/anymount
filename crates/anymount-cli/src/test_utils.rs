use std::{cell::Cell, path::Path, rc::Rc};

use anymount::domain::{
    ConnectMountError, DisconnectMountError, Mount, UnregisterMountError,
};

pub fn mock_mount(
    disconnects: &Rc<Cell<usize>>,
    fail_disconnect: bool,
) -> Box<dyn Mount> {
    Box::new(MockMount {
        disconnects: Rc::clone(disconnects),
        fail_disconnect,
    })
}

struct MockMount {
    disconnects: Rc<Cell<usize>>,
    fail_disconnect: bool,
}

#[async_trait::async_trait(?Send)]
impl Mount for MockMount {
    fn name(&self) -> &str {
        "demo"
    }

    fn root(&self) -> &Path {
        Path::new("demo")
    }

    fn is_connected(&self) -> bool {
        self.disconnects.get() == 0
    }

    async fn connect(&self) -> Result<(), ConnectMountError> {
        unreachable!("mount is already connected")
    }

    async fn disconnect(&self) -> Result<(), DisconnectMountError> {
        tokio::task::yield_now().await;
        self.disconnects.set(self.disconnects.get() + 1);
        if self.fail_disconnect {
            return Err(DisconnectMountError {
                path: self.root().into(),
                message: "test disconnect failure".into(),
            });
        }
        Ok(())
    }

    async fn unregister(&self) -> Result<(), UnregisterMountError> {
        unreachable!("disconnect must not unregister a saved mount")
    }
}

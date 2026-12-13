use async_trait::async_trait;
use std::cell::Cell;

use crate::domain::{ConfigMetadata, Driver, Mount, MountError};
use crate::drivers::OpenConnector;
use crate::test_utils::mocks::NoOpMount;

pub struct NoOpDriver(Cell<Option<OpenConnector>>);

impl NoOpDriver {
    pub fn new(open: OpenConnector) -> Self {
        Self(Cell::new(Some(open)))
    }
}

#[async_trait(?Send)]
impl Driver for NoOpDriver {
    async fn mount(
        &self,
        config: &ConfigMetadata,
    ) -> Result<Box<dyn Mount>, MountError> {
        let open =
            self.0.take().ok_or_else(|| MountError::CannotMountAtPath {
                path: config.path.clone(),
                message: "driver has already been used to mount".into(),
            })?;
        open()?;
        tokio::task::yield_now().await;
        Ok(Box::new(NoOpMount::default()))
    }

    async fn unmount(&self, _name: &str) -> Result<(), MountError> {
        tokio::task::yield_now().await;
        Ok(())
    }
}

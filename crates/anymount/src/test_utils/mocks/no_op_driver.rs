use async_trait::async_trait;
use std::path::Path;

use crate::domain::OpenConnector;
use crate::domain::{Driver, Mount, MountError};
use crate::test_utils::mocks::NoOpMount;

pub struct NoOpDriver;

#[async_trait(?Send)]
impl Driver for NoOpDriver {
    async fn mount(
        &self,
        _name: &str,
        _path: &Path,
        open: OpenConnector,
    ) -> Result<Box<dyn Mount>, MountError> {
        open()?;
        tokio::task::yield_now().await;
        Ok(Box::new(NoOpMount::default()))
    }

    async fn unmount(&self, _name: &str) -> Result<(), MountError> {
        tokio::task::yield_now().await;
        Ok(())
    }
}

use async_trait::async_trait;

use crate::domain::{ConnectorContext, Driver, Mount, MountConfig, MountError};
use crate::test_utils::mocks::NoOpMount;

pub struct NoOpDriver;

#[async_trait(?Send)]
impl Driver for NoOpDriver {
    async fn mount(
        &self,
        _mount: &MountConfig,
        _context: &ConnectorContext,
    ) -> Result<Box<dyn Mount>, MountError> {
        tokio::task::yield_now().await;
        Ok(Box::new(NoOpMount::default()))
    }

    async fn unmount(&self, _name: &str) -> Result<(), MountError> {
        tokio::task::yield_now().await;
        Ok(())
    }
}

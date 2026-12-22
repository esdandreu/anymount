use async_trait::async_trait;

use super::NoOpMount;
use crate::domain::{Driver, DriverConfig, Mount, MountConfig, MountError};

#[derive(serde::Serialize, serde::Deserialize)]
struct ConnectingDriver;

#[typetag::serde(name = "test-connecting")]
impl DriverConfig for ConnectingDriver {
    fn init(&self) -> Box<dyn Driver> {
        Box::new(Self)
    }
}

#[async_trait(?Send)]
impl Driver for ConnectingDriver {
    async fn mount(
        &self,
        config: &MountConfig,
    ) -> Result<Box<dyn Mount>, MountError> {
        config
            .storage
            .create_connector(config.name.clone())
            .connect()
            .await?;
        Ok(Box::new(NoOpMount::default()))
    }

    async fn unmount(&self, _: &str) -> Result<(), MountError> {
        Ok(())
    }
}

use crate::{
    domain::{Driver, DriverConfig},
    drivers::{DriverAdapter, DriverProvider, OpenConnector},
    test_utils::mocks::NoOpDriver,
};

#[derive(serde::Serialize, serde::Deserialize)]
pub struct NoOpDriverConfig;

#[typetag::serde(name = "no-op")]
impl DriverConfig for NoOpDriverConfig {}

impl DriverProvider for NoOpDriverConfig {
    fn init(&self, open: OpenConnector) -> Box<dyn Driver> {
        Box::new(NoOpDriver::new(open))
    }
}

inventory::submit! { DriverAdapter::new::<NoOpDriverConfig>() }

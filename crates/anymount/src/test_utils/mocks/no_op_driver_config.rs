use crate::drivers::OpenConnector;
use crate::test_utils::mocks::NoOpDriver;
use crate::{domain::Driver, drivers::DriverConfig};

#[derive(serde::Serialize, serde::Deserialize)]
pub struct NoOpDriverConfig;

#[typetag::serde(name = "no-op")]
impl DriverConfig for NoOpDriverConfig {
    fn init(&self) -> Box<dyn Driver<OpenConnector>> {
        Box::new(NoOpDriver::default())
    }
}

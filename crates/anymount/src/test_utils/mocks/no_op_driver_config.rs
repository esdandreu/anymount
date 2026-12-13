use crate::{
    domain::DriverConfig, drivers::DriverAdapter, test_utils::mocks::NoOpDriver,
};

#[derive(serde::Serialize, serde::Deserialize)]
pub struct NoOpDriverConfig;

#[typetag::serde(name = "no-op")]
impl DriverConfig for NoOpDriverConfig {}

impl From<&NoOpDriverConfig> for NoOpDriver {
    fn from(_: &NoOpDriverConfig) -> Self {
        Self
    }
}

inventory::submit! { DriverAdapter::new::<NoOpDriverConfig, NoOpDriver>() }

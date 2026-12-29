use super::Driver;

#[typetag::serde(tag = "type")]
pub trait DriverConfig: Send + Sync {
    /// Constructs the driver without opening mounted storage.
    fn init(&self) -> Box<dyn Driver>;

    fn kind(&self) -> &'static str {
        std::any::type_name::<Self>()
    }
}

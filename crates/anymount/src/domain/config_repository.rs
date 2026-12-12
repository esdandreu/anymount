use super::{ConfigMetadata, LoadedConfig, RuntimeBounds};

pub trait ConfigRepository: RuntimeBounds {
    fn list(&self) -> Box<dyn Iterator<Item = ConfigMetadata> + '_>;

    fn find(&self, name: &str) -> Result<LoadedConfig, ConfigLookupError>;
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigLookupError {
    #[error("configuration '{name}' was not found or is ambiguous")]
    NotFound { name: String },
    #[error("configuration is invalid")]
    Invalid,
    #[error("configuration is already owned by another session")]
    Busy,
    #[error("configuration ownership could not be established")]
    Unavailable,
}

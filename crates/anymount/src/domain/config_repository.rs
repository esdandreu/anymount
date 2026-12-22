use super::Config;

pub trait ConfigRepository {
    type Record: AsRef<Config>;

    /// Lists saved settings, including credentials, without locking records.
    fn list(&self) -> Box<dyn Iterator<Item = Config> + '_>;

    fn find(&self, name: &str) -> Result<Self::Record, ConfigLookupError>;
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

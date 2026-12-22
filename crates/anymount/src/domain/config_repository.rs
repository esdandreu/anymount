use super::Config;

pub trait ConfigRepository {
    /// Lists saved settings, including credentials.
    fn list(&self) -> Box<dyn Iterator<Item = Config> + '_>;

    /// Reads the saved settings for a named configuration.
    ///
    /// # Errors
    ///
    /// Returns an error for missing, ambiguous, or invalid settings.
    fn find(&self, name: &str) -> Result<Config, ConfigLookupError>;
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigLookupError {
    #[error("configuration '{name}' was not found or is ambiguous")]
    NotFound { name: String },
    #[error("configuration is invalid")]
    Invalid,
}

use async_trait::async_trait;

use super::{Config, ConfigUpdate};

#[async_trait(?Send)]
pub trait ConfigRepository {
    /// Lists saved settings, including credentials.
    fn list(&self) -> Box<dyn Iterator<Item = Config> + '_>;

    /// Reads the saved settings for a named configuration.
    ///
    /// # Errors
    ///
    /// Returns an error for missing, ambiguous, or invalid settings.
    fn find(&self, name: &str) -> Result<Config, ConfigLookupError>;

    /// Applies a partial update to the configuration currently named `name`.
    ///
    /// Omitted settings are unchanged. Changes in one update are applied
    /// together. The name is resolved at update time; concurrent updates
    /// need not apply in order.
    ///
    /// Dropping the future after polling it does not guarantee cancellation;
    /// the update may still be applied.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigUpdateError::Failed`] for an empty update or if the
    /// record cannot be updated. Returns
    /// [`ConfigUpdateError::DurabilityUnconfirmed`] if the update was applied
    /// but its durability could not be confirmed.
    async fn update(
        &self,
        name: &str,
        update: ConfigUpdate,
    ) -> Result<(), ConfigUpdateError>;
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigLookupError {
    #[error("configuration '{name}' was not found or is ambiguous")]
    NotFound { name: String },
    #[error("configuration is invalid")]
    Invalid,
}

/// An error applying a configuration update.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ConfigUpdateError {
    /// The update was not applied.
    #[error("could not update configuration")]
    Failed,
    /// The replacement is visible, but its crash durability is unconfirmed.
    #[error(
        "configuration was updated, but crash durability could not be confirmed"
    )]
    DurabilityUnconfirmed,
}

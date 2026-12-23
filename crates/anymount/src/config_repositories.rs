use std::sync::Arc;

use async_trait::async_trait;

use crate::domain::{
    Config, ConfigLookupError, ConfigRepository, ConfigUpdateError,
    CredentialUpdate,
};

/// Opens configurations with exclusive credential ownership.
#[async_trait(?Send)]
pub trait ManagedConfigRepository: ConfigRepository {
    /// Opens a configuration and binds subsequent saves to that record.
    ///
    /// # Errors
    ///
    /// Returns an error if lookup fails, the record is already owned, or
    /// managed credential persistence is unavailable.
    async fn open_credentials(
        &self,
        name: &str,
    ) -> Result<(Config, Arc<dyn CredentialBinding>), OpenConfigError>;
}

/// Saves credentials to the record and revision acquired at open.
#[async_trait(?Send)]
pub trait CredentialBinding: Send + Sync {
    /// Applies a credential update to the bound record.
    ///
    /// # Errors
    ///
    /// Returns a conflict if the record or credentials have been superseded,
    /// or an update error if persistence fails.
    async fn save(
        &self,
        update: &CredentialUpdate,
    ) -> Result<(), ConfigUpdateError>;
}

/// An error opening a configuration for managed credential persistence.
#[derive(Debug, thiserror::Error)]
pub enum OpenConfigError {
    /// The named configuration could not be read.
    #[error(transparent)]
    Lookup(#[from] ConfigLookupError),
    /// Another owner already holds the configuration.
    #[error("configuration credentials are already in use")]
    InUse,
    /// The repository cannot provide managed credential persistence.
    #[error("managed credential persistence is unsupported")]
    Unsupported,
    /// The configuration could not be opened safely.
    #[error("could not open configuration credentials")]
    Failed,
}

#[cfg(not(target_arch = "wasm32"))]
pub mod config_dir;

#[cfg(not(target_arch = "wasm32"))]
pub use config_dir::ConfigDir;

mod config_repository;

#[cfg(not(target_arch = "wasm32"))]
pub mod config_dir;

#[cfg(not(target_arch = "wasm32"))]
pub use config_dir::ConfigDir;

pub use config_repository::{
    ConfigLookupError, ConfigRepository, SaveCredentialsError,
};

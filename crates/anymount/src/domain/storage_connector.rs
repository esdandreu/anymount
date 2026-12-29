use async_trait::async_trait;

use super::{Authorization, Storage};

/// Opens storage handles that share a record's live provider state.
///
/// A connector can keep state on the thread that creates it.
///
/// ```
/// use anymount::domain::{ConnectStorageError, Storage, StorageConnector};
/// use std::rc::Rc;
///
/// struct LocalConnector(Rc<str>);
///
/// #[async_trait::async_trait(?Send)]
/// impl StorageConnector for LocalConnector {
///     async fn connect(&self) -> Result<Box<dyn Storage>, ConnectStorageError> {
///         Err(ConnectStorageError::Failed {
///             kind: "local",
///             message: self.0.to_string(),
///         })
///     }
/// }
///
/// let _: Box<dyn StorageConnector> = Box::new(LocalConnector("offline".into()));
/// ```
#[async_trait(?Send)]
pub trait StorageConnector {
    /// Exposes sign-in before connecting, when supported by the provider.
    fn authorization(&self) -> Option<&dyn Authorization> {
        None
    }

    /// Opens a storage connection.
    ///
    /// # Errors
    ///
    /// Returns a provider error if storage cannot be opened.
    async fn connect(&self) -> Result<Box<dyn Storage>, ConnectStorageError>;
}

#[derive(Debug, thiserror::Error)]
pub enum ConnectStorageError {
    #[error("{kind} storage is not authenticated")]
    NotAuthenticated { kind: &'static str },

    #[error("missing input for {kind} storage: {input}")]
    MissingInput {
        kind: &'static str,
        input: &'static str,
    },

    #[error("failed to connect {kind} storage: {message}")]
    Failed { kind: &'static str, message: String },
}

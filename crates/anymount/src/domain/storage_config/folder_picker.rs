use super::StorageConfig;
use crate::domain::{AccessMode, Authorization, AuthorizationError};
use async_trait::async_trait;
use serde::Serialize;

/// Prepares storage settings rooted at a selected folder.
///
/// The provider handles browsing, creation, and access grants. The application
/// presents the choices and passes the selected settings to a driver to mount.
#[async_trait(?Send)]
pub trait FolderPicker {
    /// Exposes setup sign-in when required by the provider.
    fn authorization(&self) -> Option<&dyn Authorization> {
        None
    }

    /// Lists child folders. Pass `None` to start at the provider's root.
    ///
    /// # Errors
    /// Returns an error if the parent is invalid or cannot be listed.
    async fn list(
        &self,
        parent: Option<&str>,
    ) -> Result<Vec<StorageFolder>, AuthorizationError>;

    /// Creates a child folder under the given parent or provider root.
    ///
    /// # Errors
    /// Returns an error if the name or parent is invalid or creation fails.
    async fn create(
        &self,
        parent: Option<&str>,
        name: &str,
    ) -> Result<StorageFolder, AuthorizationError>;

    /// Returns mount settings without picker credentials and a permission ID
    /// if the picker created a persistent provider grant.
    ///
    /// `writable` requests write access in addition to read access. A grant
    /// can outlive a canceled sign-in or a removed mount.
    ///
    /// # Errors
    /// Returns an error if the folder is invalid or cannot be granted access.
    async fn select(
        &self,
        folder_id: &str,
        writable: bool,
    ) -> Result<FolderSelection, AuthorizationError>;
}

impl dyn FolderPicker {
    /// Blocks creation and writable selection in read-only mode.
    pub fn restrict_access(self: Box<Self>, mode: AccessMode) -> Box<Self> {
        match mode {
            AccessMode::Read => Box::new(ReadOnlyPicker(self)),
            AccessMode::ReadWrite => self,
        }
    }
}

struct ReadOnlyPicker(Box<dyn FolderPicker>);

#[async_trait(?Send)]
impl FolderPicker for ReadOnlyPicker {
    fn authorization(&self) -> Option<&dyn Authorization> {
        self.0.authorization()
    }

    async fn list(
        &self,
        parent: Option<&str>,
    ) -> Result<Vec<StorageFolder>, AuthorizationError> {
        self.0.list(parent).await
    }

    async fn create(
        &self,
        _parent: Option<&str>,
        _name: &str,
    ) -> Result<StorageFolder, AuthorizationError> {
        Err(AuthorizationError::PermissionDenied)
    }

    async fn select(
        &self,
        folder_id: &str,
        writable: bool,
    ) -> Result<FolderSelection, AuthorizationError> {
        if writable {
            return Err(AuthorizationError::PermissionDenied);
        }
        self.0.select(folder_id, false).await
    }
}

/// Identifies a folder offered by a storage picker.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct StorageFolder {
    /// Opaque identifier to pass back to the picker.
    pub id: String,
    /// Display name supplied by the provider.
    pub name: String,
}

/// Provider settings and any persistent permission created by a folder picker.
#[derive(Serialize)]
pub struct FolderSelection {
    pub config: Box<dyn StorageConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_id: Option<String>,
}

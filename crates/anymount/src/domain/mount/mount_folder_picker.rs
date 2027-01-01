use crate::domain::{
    AccessMode, Authorization, AuthorizationError, FolderPicker,
    FolderSelection, StorageFolder,
};
use async_trait::async_trait;
use std::fmt;

/// Applies a source mount's access policy to folder picking.
pub struct MountFolderPicker {
    picker: Box<dyn FolderPicker>,
    mode: AccessMode,
}

impl MountFolderPicker {
    /// Combines an already created picker with its source mount's access mode.
    pub fn new(picker: Box<dyn FolderPicker>, mode: AccessMode) -> Self {
        Self { picker, mode }
    }

    /// Returns the source mount's access mode for setup authorization.
    pub fn access_mode(&self) -> AccessMode {
        self.mode
    }

    fn require_writable(&self) -> Result<(), AuthorizationError> {
        match self.mode {
            AccessMode::Read => Err(AuthorizationError::PermissionDenied),
            AccessMode::ReadWrite => Ok(()),
        }
    }
}

impl fmt::Debug for MountFolderPicker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MountFolderPicker")
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

#[async_trait(?Send)]
impl FolderPicker for MountFolderPicker {
    fn authorization(&self) -> Option<&dyn Authorization> {
        self.picker.authorization()
    }

    async fn list(
        &self,
        parent: Option<&str>,
    ) -> Result<Vec<StorageFolder>, AuthorizationError> {
        self.picker.list(parent).await
    }

    async fn create(
        &self,
        parent: Option<&str>,
        name: &str,
    ) -> Result<StorageFolder, AuthorizationError> {
        self.require_writable()?;
        self.picker.create(parent, name).await
    }

    async fn select(
        &self,
        folder_id: &str,
        writable: bool,
    ) -> Result<FolderSelection, AuthorizationError> {
        if writable {
            self.require_writable()?;
        }
        self.picker.select(folder_id, writable).await
    }
}

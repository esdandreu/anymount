use crate::domain::{
    AccessMode, Authorization, AuthorizationError, FolderPicker,
    FolderSelection, StorageFolder,
};
use async_trait::async_trait;

/// A folder picker that cannot create folders or request write grants.
pub struct ReadOnlyPicker(Box<dyn FolderPicker>);

impl ReadOnlyPicker {
    /// Wraps the picker only when the mount permits read access alone.
    pub fn restrict(
        picker: Box<dyn FolderPicker>,
        mode: AccessMode,
    ) -> Box<dyn FolderPicker> {
        match mode {
            AccessMode::Read => Box::new(Self(picker)),
            AccessMode::ReadWrite => picker,
        }
    }
}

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

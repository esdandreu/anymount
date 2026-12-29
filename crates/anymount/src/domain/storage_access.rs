use async_trait::async_trait;

/// Checks permission to access the storage root.
#[async_trait(?Send)]
pub trait StorageAccess {
    /// Returns whether access is granted, optionally prompting the user.
    ///
    /// # Errors
    ///
    /// Returns an error if permission cannot be checked or requested.
    async fn check(
        &self,
        request_permission: bool,
    ) -> Result<bool, StorageAccessError>;
}

/// Permission checking or requesting failed.
#[derive(Debug, thiserror::Error)]
pub enum StorageAccessError {
    #[error("storage permission denied")]
    PermissionDenied,
    #[error("storage operation failed: {message}")]
    Failed { message: String },
}

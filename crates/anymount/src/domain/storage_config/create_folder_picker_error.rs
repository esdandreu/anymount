use crate::domain::AuthorizationError;

/// Explains why a storage configuration cannot create a picker.
#[derive(Debug, thiserror::Error)]
pub enum CreateFolderPickerError {
    #[error("storage does not support folder picking")]
    NotSupported,
    #[error(transparent)]
    Authorization(#[from] AuthorizationError),
}

use std::path::{Component, Path, PathBuf};

use super::StoragePath;

/// Reports a path that cannot be resolved within a storage root.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error(
    "storage paths must be relative and contain only normal components: {path:?}"
)]
pub struct InvalidStoragePath {
    path: PathBuf,
}

impl InvalidStoragePath {
    /// Returns the rejected path.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl TryFrom<PathBuf> for StoragePath {
    type Error = InvalidStoragePath;

    fn try_from(path: PathBuf) -> Result<Self, Self::Error> {
        let is_valid = path.as_os_str().is_empty()
            || path
                .components()
                .all(|component| matches!(component, Component::Normal(_)));
        if is_valid {
            Ok(Self(path))
        } else {
            Err(InvalidStoragePath { path })
        }
    }
}

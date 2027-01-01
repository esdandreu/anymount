use serde::Serialize;

/// Identifies a folder offered by a storage picker.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct StorageFolder {
    /// Opaque identifier to pass back to the picker.
    pub id: String,
    /// Display name supplied by the provider.
    pub name: String,
}

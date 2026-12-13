use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigMetadata {
    pub name: String,
    pub path: PathBuf,
    pub storage_type: String,
}

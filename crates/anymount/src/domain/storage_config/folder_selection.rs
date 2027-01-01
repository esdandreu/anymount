use serde::Serialize;

use super::StorageConfig;

/// Mount settings and any persistent permission created by a folder picker.
#[derive(Serialize)]
pub struct FolderSelection {
    pub config: Box<dyn StorageConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_id: Option<String>,
}

use super::StorageConfig;
use serde::{Serialize, Serializer};

#[derive(Serialize)]
struct TaggedStorageConfig<'a> {
    #[serde(rename = "type")]
    tag: &'static str,
    #[serde(flatten)]
    settings: &'a dyn erased_serde::Serialize,
}

impl Serialize for dyn StorageConfig {
    fn serialize<S: Serializer>(
        &self,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        TaggedStorageConfig {
            tag: self.kind(),
            settings: self,
        }
        .serialize(serializer)
    }
}

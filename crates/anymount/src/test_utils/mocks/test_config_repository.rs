use crate::domain::{
    Config, ConfigLookupError, ConfigMetadata, ConfigRecordId,
    ConfigRepository, LoadedConfig, MountConfig, SaveCredentialsError,
    StorageConfig,
};
use async_trait::async_trait;

use super::EmptyStorageConfig;

pub struct TestConfigRepository(pub Vec<(&'static str, &'static str)>);

#[async_trait(?Send)]
impl ConfigRepository for TestConfigRepository {
    fn list(&self) -> Box<dyn Iterator<Item = ConfigMetadata> + '_> {
        Box::new(self.0.iter().map(|(name, path)| ConfigMetadata {
            name: (*name).to_owned(),
            path: (*path).into(),
            storage_type: EmptyStorageConfig.kind().to_owned(),
        }))
    }

    fn find(&self, name: &str) -> Result<LoadedConfig, ConfigLookupError> {
        let mut matches =
            self.0.iter().filter(|(candidate, _)| *candidate == name);
        let found = matches.next();
        if matches.next().is_some() {
            return Err(ConfigLookupError::NotFound {
                name: name.to_owned(),
            });
        }
        let (_, path) = found.ok_or_else(|| ConfigLookupError::NotFound {
            name: name.to_owned(),
        })?;
        LoadedConfig::new(
            Config {
                mount: MountConfig {
                    name: name.to_owned(),
                    path: (*path).into(),
                    storage: Box::new(EmptyStorageConfig),
                },
                driver: None,
            },
            name.to_owned(),
        )
        .map_err(|_| ConfigLookupError::Invalid)
    }

    async fn save_credentials(
        &self,
        _record_id: &ConfigRecordId,
        _after_generation: u64,
    ) -> Result<Option<u64>, SaveCredentialsError> {
        Err(SaveCredentialsError)
    }
}

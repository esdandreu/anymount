use anymount::{
    ConfigMetadata, ConfigRepository, LoadedConfig,
    config::ConfigRecordId,
    config_repositories::{ConfigLookupError, SaveCredentialsError},
};

#[derive(Debug)]
pub struct MockConfigRepository<L, F>(pub L, pub F);

#[async_trait::async_trait(?Send)]
impl<L, F, I> ConfigRepository for MockConfigRepository<L, F>
where
    L: Fn() -> I,
    F: Fn(&str) -> Result<LoadedConfig, ConfigLookupError>,
    I: IntoIterator<Item = ConfigMetadata>,
    I::IntoIter: 'static,
{
    fn list(&self) -> Box<dyn Iterator<Item = ConfigMetadata> + '_> {
        Box::new((self.0)().into_iter())
    }

    fn find(&self, name: &str) -> Result<LoadedConfig, ConfigLookupError> {
        (self.1)(name)
    }

    async fn save_credentials(
        &self,
        _: &ConfigRecordId,
    ) -> Result<Option<u64>, SaveCredentialsError> {
        Err(SaveCredentialsError)
    }
}

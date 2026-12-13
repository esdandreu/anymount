use anymount::{
    ConfigLookupError, ConfigMetadata, ConfigRepository, LoadedConfig,
    SaveCredentialsError, domain::RecordCredentialUpdate,
    loaded_config::ConfigRecordId,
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
    type Record = LoadedConfig;
    type RecordId = ConfigRecordId;

    fn list(&self) -> Box<dyn Iterator<Item = ConfigMetadata> + '_> {
        Box::new((self.0)().into_iter())
    }

    fn find(&self, name: &str) -> Result<LoadedConfig, ConfigLookupError> {
        (self.1)(name)
    }

    async fn save_credentials(
        &self,
        _: RecordCredentialUpdate<ConfigRecordId>,
    ) -> Result<Option<u64>, SaveCredentialsError> {
        Err(SaveCredentialsError)
    }
}

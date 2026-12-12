use anymount::{
    ConfigMetadata, ConfigRepository, LoadedConfig,
    domain::{ConfigLookupError, RuntimeBounds},
};

#[derive(Debug)]
pub struct MockConfigRepository<L, F>(pub L, pub F);

impl<L, F, I> ConfigRepository for MockConfigRepository<L, F>
where
    L: Fn() -> I + RuntimeBounds,
    F: Fn(&str) -> Result<LoadedConfig, ConfigLookupError> + RuntimeBounds,
    I: IntoIterator<Item = ConfigMetadata>,
    I::IntoIter: 'static,
{
    fn list(&self) -> Box<dyn Iterator<Item = ConfigMetadata> + '_> {
        Box::new((self.0)().into_iter())
    }

    fn find(&self, name: &str) -> Result<LoadedConfig, ConfigLookupError> {
        (self.1)(name)
    }
}

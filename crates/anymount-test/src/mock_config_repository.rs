use anymount::{Config, ConfigLookupError, ConfigRepository, LoadedConfig};

#[derive(Debug)]
pub struct MockConfigRepository<L, F>(pub L, pub F);

impl<L, F, I> ConfigRepository for MockConfigRepository<L, F>
where
    L: Fn() -> I,
    F: Fn(&str) -> Result<LoadedConfig, ConfigLookupError>,
    I: IntoIterator<Item = Config>,
    I::IntoIter: 'static,
{
    type Record = LoadedConfig;

    fn list(&self) -> Box<dyn Iterator<Item = Config> + '_> {
        Box::new((self.0)().into_iter())
    }

    fn find(&self, name: &str) -> Result<LoadedConfig, ConfigLookupError> {
        (self.1)(name)
    }
}

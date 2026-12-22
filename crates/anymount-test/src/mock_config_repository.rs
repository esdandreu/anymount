use anymount::{Config, ConfigLookupError, ConfigRepository};

#[derive(Debug)]
pub struct MockConfigRepository<L, F>(pub L, pub F);

impl<L, F, I> ConfigRepository for MockConfigRepository<L, F>
where
    L: Fn() -> I,
    F: Fn(&str) -> Result<Config, ConfigLookupError>,
    I: IntoIterator<Item = Config>,
    I::IntoIter: 'static,
{
    fn list(&self) -> Box<dyn Iterator<Item = Config> + '_> {
        Box::new((self.0)().into_iter())
    }

    fn find(&self, name: &str) -> Result<Config, ConfigLookupError> {
        (self.1)(name)
    }
}

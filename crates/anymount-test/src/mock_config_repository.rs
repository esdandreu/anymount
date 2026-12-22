use anymount::{
    Config, ConfigLookupError, ConfigRepository, SaveCredentialsError,
    domain::CredentialUpdate,
};
use async_trait::async_trait;

#[derive(Debug)]
pub struct MockConfigRepository<L, F>(pub L, pub F);

#[async_trait(?Send)]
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

    async fn save_credentials(
        &self,
        _name: &str,
        _update: CredentialUpdate,
    ) -> Result<(), SaveCredentialsError> {
        Err(SaveCredentialsError)
    }
}

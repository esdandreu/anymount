pub trait ConfigRepository {
    type Config;
    type Iter<'a>: Iterator<Item = Self::Config>
    where
        Self: 'a;

    fn list(&self) -> Self::Iter<'_>;

    fn config_name(config: &Self::Config) -> &str;

    /// Finds a mount configuration by name in this repository.
    fn find(&self, name: &str) -> Result<Self::Config, ConfigLookupError> {
        let mut matches = self
            .list()
            .filter(|config| Self::config_name(config) == name);
        let config = matches.next();
        if matches.next().is_some() {
            return Err(ConfigLookupError {
                name: name.to_owned(),
            });
        }
        config.ok_or_else(|| ConfigLookupError {
            name: name.to_owned(),
        })
    }
}

#[derive(Debug, thiserror::Error)]
#[error("configuration '{name}' was not found or is ambiguous")]
pub struct ConfigLookupError {
    pub name: String,
}

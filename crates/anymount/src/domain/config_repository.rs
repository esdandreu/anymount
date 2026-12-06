use super::LoadedConfig;

pub trait ConfigRepository {
    type Iter<'a>: Iterator<Item = LoadedConfig>
    where
        Self: 'a;

    fn list(&self) -> Self::Iter<'_>;

    /// Finds a mount configuration by name in this repository.
    fn find(&self, name: &str) -> Result<LoadedConfig, ConfigLookupError> {
        let mut matches = self
            .list()
            .filter(|record| record.config().mount.name == name);
        let record = matches.next();
        if matches.next().is_some() {
            return Err(ConfigLookupError {
                name: name.to_owned(),
            });
        }
        record.ok_or_else(|| ConfigLookupError {
            name: name.to_owned(),
        })
    }
}

#[derive(Debug, thiserror::Error)]
#[error("configuration '{name}' was not found or is ambiguous")]
pub struct ConfigLookupError {
    pub name: String,
}

#[cfg(test)]
mod tests {
    use super::ConfigRepository;
    use crate::test_utils::mocks::TestConfigRepository;

    #[test]
    fn find_rejects_multiple_valid_records_with_the_same_name() {
        let repository =
            TestConfigRepository(vec![("demo", "/first"), ("demo", "/second")]);
        assert!(repository.find("demo").is_err());
        assert!(repository.find("missing").is_err());

        let repository = TestConfigRepository(vec![("demo", "/first")]);
        assert_eq!(
            repository.find("demo").unwrap().config().mount.path,
            std::path::Path::new("/first")
        );
    }
}

use super::Config;

pub trait ConfigRepository {
    type Iter<'a>: Iterator<Item = Config>
    where
        Self: 'a;

    fn list(&self) -> Self::Iter<'_>;

    /// Finds a mount configuration by name in this repository.
    fn find(&self, name: &str) -> Result<Config, ConfigLookupError> {
        let mut matches =
            self.list().filter(|config| config.mount.name == name);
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

#[cfg(test)]
mod tests {
    use super::ConfigRepository;
    use crate::{
        domain::{Config, MountConfig},
        test_utils::{MockConfigRepository, mocks::EmptyStorageConfig},
    };

    fn repository<'a>(paths: &'a [&'a str]) -> impl ConfigRepository + 'a {
        MockConfigRepository(move || {
            paths
                .iter()
                .map(|path| Config {
                    mount: MountConfig {
                        name: "demo".to_owned(),
                        path: (*path).into(),
                        storage: Box::new(EmptyStorageConfig),
                    },
                    driver: None,
                })
                .collect::<Vec<_>>()
        })
    }

    #[test]
    fn find_rejects_multiple_valid_records_with_the_same_name() {
        let ambiguous = repository(&["/first", "/second"]);
        assert!(ambiguous.find("demo").is_err());
        assert!(ambiguous.find("missing").is_err());

        let repository = repository(&["/first"]);
        assert_eq!(
            repository.find("demo").unwrap().mount.path,
            std::path::Path::new("/first")
        );
    }
}

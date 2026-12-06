use crate::domain::{Config, ConfigRepository, MountConfig};

use super::EmptyStorageConfig;

pub struct TestConfigRepository(pub Vec<(&'static str, &'static str)>);

impl ConfigRepository for TestConfigRepository {
    type Iter<'a> = std::vec::IntoIter<Config>;

    fn list(&self) -> Self::Iter<'_> {
        self.0
            .iter()
            .map(|(name, path)| Config {
                mount: MountConfig {
                    name: (*name).to_owned(),
                    path: (*path).into(),
                    storage: Box::new(EmptyStorageConfig),
                },
                driver: None,
            })
            .collect::<Vec<_>>()
            .into_iter()
    }
}

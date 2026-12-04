use crate::domain::{Config, ConfigRepository, LoadedConfig, MountConfig};

use super::EmptyStorageConfig;

pub struct TestConfigRepository(pub Vec<(&'static str, &'static str)>);

impl ConfigRepository for TestConfigRepository {
    type Iter<'a> = std::vec::IntoIter<LoadedConfig>;

    fn list(&self) -> Self::Iter<'_> {
        self.0
            .iter()
            .map(|(name, path)| {
                LoadedConfig::new(Config {
                    mount: MountConfig {
                        name: (*name).to_owned(),
                        path: (*path).into(),
                        storage: Box::new(EmptyStorageConfig),
                    },
                    driver: None,
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
    }
}

use std::sync::{Arc, Mutex};

use anymount::{
    Config, ConfigLookupError, ConfigRepository,
    config_repositories::{
        CredentialBinding, ManagedConfigRepository, OpenConfigError,
    },
    domain::{ConfigUpdate, ConfigUpdateError, MountConfig},
    storages::OneDriveConfig,
};
use async_trait::async_trait;

#[derive(Clone)]
pub struct TestCatalog(Arc<Mutex<Vec<(&'static str, &'static str)>>>);

impl TestCatalog {
    pub fn new(entries: Vec<(&'static str, &'static str)>) -> Self {
        Self(Arc::new(Mutex::new(entries)))
    }

    pub fn set(&self, entries: Vec<(&'static str, &'static str)>) {
        *self.0.lock().expect("catalog") = entries;
    }
}

fn config(name: &str, path: &str) -> Config {
    Config {
        mount: MountConfig {
            name: name.to_owned(),
            path: path.into(),
            storage: Box::new(OneDriveConfig {
                root: "/".into(),
                endpoint: "https://example.invalid".to_owned(),
                access_token: None,
                refresh_token: None,
                client_id: None,
                token_expiry_buffer_secs: None,
            }),
        },
        driver: None,
    }
}

#[async_trait(?Send)]
impl ConfigRepository for TestCatalog {
    fn list(&self) -> Box<dyn Iterator<Item = Config> + '_> {
        let entries = self.0.lock().expect("catalog");
        Box::new(
            entries
                .iter()
                .map(|(name, path)| config(name, path))
                .collect::<Vec<_>>()
                .into_iter(),
        )
    }

    fn find(&self, name: &str) -> Result<Config, ConfigLookupError> {
        let entries = self.0.lock().expect("catalog");
        let mut matches =
            entries.iter().filter(|(candidate, _)| *candidate == name);
        let missing = || ConfigLookupError::NotFound {
            name: name.to_owned(),
        };
        let (_, path) = matches.next().ok_or_else(missing)?;
        if matches.next().is_some() {
            return Err(missing());
        }
        Ok(config(name, path))
    }

    async fn update(
        &self,
        _name: &str,
        _update: ConfigUpdate,
    ) -> Result<(), ConfigUpdateError> {
        Err(ConfigUpdateError::Failed)
    }
}

#[async_trait(?Send)]
impl ManagedConfigRepository for TestCatalog {
    async fn open_credentials(
        &self,
        name: &str,
    ) -> Result<(Config, Arc<dyn CredentialBinding>), OpenConfigError> {
        self.find(name).map_err(OpenConfigError::Lookup)?;
        Err(OpenConfigError::Unsupported)
    }
}

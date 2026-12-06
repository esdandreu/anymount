use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use anymount::{
    Config, ConfigMetadata, ConfigRepository, LoadedConfig,
    domain::{
        ConfigLookupError, ConfigRecordId, MountConfig, SaveCredentialsError,
    },
    storages::OneDriveConfig,
};

#[derive(Clone, Default)]
pub struct MockConfigRepository(
    pub Arc<Mutex<Vec<(String, PathBuf)>>>,
    pub Arc<Mutex<Option<PathBuf>>>,
    Arc<AtomicUsize>,
);

impl MockConfigRepository {
    pub fn new(records: Vec<(String, PathBuf)>) -> Self {
        Self(
            Arc::new(Mutex::new(records)),
            Arc::default(),
            Arc::default(),
        )
    }

    pub fn reads(&self) -> usize {
        self.2.load(Ordering::Relaxed)
    }
}

#[async_trait::async_trait(?Send)]
impl ConfigRepository for MockConfigRepository {
    fn list(&self) -> Box<dyn Iterator<Item = ConfigMetadata> + '_> {
        self.2.fetch_add(1, Ordering::Relaxed);
        Box::new(
            self.0
                .lock()
                .unwrap()
                .iter()
                .map(|(name, path)| config(name, path.clone()).into())
                .collect::<Vec<_>>()
                .into_iter(),
        )
    }

    fn find(&self, name: &str) -> Result<LoadedConfig, ConfigLookupError> {
        let not_found = || ConfigLookupError::NotFound {
            name: name.to_owned(),
        };
        let mut matches = self.list().filter(|record| record.name == name);
        let record = matches.next().ok_or_else(not_found)?;
        if matches.next().is_some() {
            return Err(not_found());
        }
        *self.1.lock().unwrap() = Some(record.path.clone());
        LoadedConfig::new(config(&record.name, record.path), name.to_owned())
            .map_err(|_| ConfigLookupError::Invalid)
    }

    async fn save_credentials(
        &self,
        _: &ConfigRecordId,
        _: u64,
    ) -> Result<Option<u64>, SaveCredentialsError> {
        Err(SaveCredentialsError)
    }
}

fn config(name: &str, path: PathBuf) -> Config {
    Config {
        mount: MountConfig {
            name: name.to_owned(),
            path,
            storage: Box::new(OneDriveConfig {
                root: "/".into(),
                endpoint: "https://graph.microsoft.com/v1.0".to_owned(),
                access_token: None,
                refresh_token: None,
                client_id: None,
                token_expiry_buffer_secs: None,
                expires_at: None,
                scopes: None,
                binding: None,
                credential_generation: 0,
            }),
        },
        driver: None,
    }
}

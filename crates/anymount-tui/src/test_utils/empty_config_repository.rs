use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use anymount::domain::{ConfigRecordId, SaveCredentialsError};
use anymount::{ConfigMetadata, ConfigRepository};

#[derive(Clone, Default)]
pub struct EmptyConfigRepository {
    reads: Arc<AtomicUsize>,
}

impl EmptyConfigRepository {
    pub fn reads(&self) -> usize {
        self.reads.load(Ordering::Relaxed)
    }
}

#[async_trait::async_trait(?Send)]
impl ConfigRepository for EmptyConfigRepository {
    fn list(&self) -> Box<dyn Iterator<Item = ConfigMetadata> + '_> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        Box::new(std::iter::empty())
    }

    fn find(
        &self,
        name: &str,
    ) -> Result<anymount::LoadedConfig, anymount::domain::ConfigLookupError>
    {
        self.reads.fetch_add(1, Ordering::Relaxed);
        Err(anymount::domain::ConfigLookupError::NotFound {
            name: name.to_owned(),
        })
    }

    async fn save_credentials(
        &self,
        _record_id: &ConfigRecordId,
        _after_generation: u64,
    ) -> Result<Option<u64>, SaveCredentialsError> {
        Err(SaveCredentialsError)
    }
}

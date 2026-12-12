use crate::domain::{
    ConfigMetadata, ConfigRecordId, ConfigRepository, SaveCredentialsError,
};
use futures::channel::oneshot;
use std::sync::Mutex;

pub struct ObservedConfigRepository<R> {
    repository: R,
    outcomes: std::sync::mpsc::Sender<(u64, Result<(), SaveCredentialsError>)>,
    pause: Mutex<Option<(std::sync::mpsc::Sender<u64>, oneshot::Receiver<()>)>>,
}

impl<R> ObservedConfigRepository<R> {
    pub fn new(
        repository: R,
    ) -> (
        Self,
        std::sync::mpsc::Receiver<(u64, Result<(), SaveCredentialsError>)>,
    ) {
        let (outcomes, receiver) = std::sync::mpsc::channel();
        (
            Self {
                repository,
                outcomes,
                pause: Mutex::new(None),
            },
            receiver,
        )
    }

    pub fn pause_next_save(
        &self,
    ) -> (std::sync::mpsc::Receiver<u64>, oneshot::Sender<()>) {
        let (started, started_rx) = std::sync::mpsc::channel();
        let (release, release_rx) = oneshot::channel();
        *self.pause.lock().expect("pause") = Some((started, release_rx));
        (started_rx, release)
    }
}

#[async_trait::async_trait(?Send)]
impl<R: ConfigRepository> ConfigRepository for ObservedConfigRepository<R> {
    fn list(&self) -> Box<dyn Iterator<Item = ConfigMetadata> + '_> {
        self.repository.list()
    }

    fn find(
        &self,
        name: &str,
    ) -> Result<crate::domain::LoadedConfig, crate::domain::ConfigLookupError>
    {
        self.repository.find(name)
    }

    async fn save_credentials(
        &self,
        record_id: &ConfigRecordId,
        after_generation: u64,
    ) -> Result<Option<u64>, SaveCredentialsError> {
        let generation = record_id
            .credential_snapshot(after_generation)
            .map(|update| update.generation);
        let Some(generation) = generation else {
            return self
                .repository
                .save_credentials(record_id, after_generation)
                .await;
        };
        let pause = self.pause.lock().expect("pause").take();
        if let Some((started, release)) = pause {
            let _ = started.send(generation);
            let _ = release.await;
        }
        let outcome = self
            .repository
            .save_credentials(record_id, after_generation)
            .await;
        let reported = outcome.ok().flatten().unwrap_or(generation);
        let _ = self.outcomes.send((reported, outcome.map(|_| ())));
        outcome
    }
}

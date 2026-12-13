use crate::{
    ConfigLookupError, ConfigMetadata, ConfigRepository, SaveCredentialsError,
    domain::RecordCredentialUpdate, loaded_config::ConfigRecordId,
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
impl<R: ConfigRepository<RecordId = ConfigRecordId>> ConfigRepository
    for ObservedConfigRepository<R>
{
    type Record = R::Record;
    type RecordId = R::RecordId;

    fn list(&self) -> Box<dyn Iterator<Item = ConfigMetadata> + '_> {
        self.repository.list()
    }

    fn find(&self, name: &str) -> Result<Self::Record, ConfigLookupError> {
        self.repository.find(name)
    }

    async fn save_credentials(
        &self,
        update: RecordCredentialUpdate<ConfigRecordId>,
    ) -> Result<Option<u64>, SaveCredentialsError> {
        let generation = update.update.generation;
        let pause = self.pause.lock().expect("pause").take();
        if let Some((started, release)) = pause {
            let _ = started.send(generation);
            let _ = release.await;
        }
        let outcome = self.repository.save_credentials(update).await;
        if outcome != Ok(None) {
            let reported = outcome.ok().flatten().unwrap_or(generation);
            let _ = self.outcomes.send((reported, outcome.map(|_| ())));
        }
        outcome
    }
}

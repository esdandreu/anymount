use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use async_trait::async_trait;

use crate::{
    config_repositories::CredentialBinding,
    domain::{ConfigUpdateError, CredentialUpdate},
};

#[derive(Default)]
pub struct FakeCredentialBinding {
    pub fail: AtomicBool,
    pub conflict: AtomicBool,
    pub attempts: AtomicUsize,
    pub gate: Mutex<Option<futures::channel::oneshot::Receiver<()>>>,
    pub generations: Mutex<Vec<u64>>,
}

#[async_trait(?Send)]
impl CredentialBinding for FakeCredentialBinding {
    async fn save(
        &self,
        update: &CredentialUpdate,
    ) -> Result<(), ConfigUpdateError> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        let gate = self.gate.lock().expect("gate lock").take();
        if let Some(gate) = gate {
            let _ = gate.await;
        }
        if self.conflict.load(Ordering::SeqCst) {
            return Err(ConfigUpdateError::Conflict);
        }
        if self.fail.load(Ordering::SeqCst) {
            return Err(ConfigUpdateError::Failed);
        }
        self.generations
            .lock()
            .expect("generations lock")
            .push(update.generation);
        Ok(())
    }
}

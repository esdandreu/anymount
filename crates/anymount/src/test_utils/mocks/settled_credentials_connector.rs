use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use async_trait::async_trait;

use crate::domain::{
    Authorization, AuthorizationAttempt, ConnectStorageError, CredentialEdit,
    CredentialUpdate, RetryRenewalOutcome, Storage, StorageConnector,
};

#[derive(Debug)]
pub struct SettledCredentialsConnector {
    settled: Arc<AtomicBool>,
    pub retry_outcome: Mutex<RetryRenewalOutcome>,
}

impl Default for SettledCredentialsConnector {
    fn default() -> Self {
        Self::new(Arc::new(AtomicBool::new(false)))
    }
}

impl SettledCredentialsConnector {
    pub fn new(settled: Arc<AtomicBool>) -> Self {
        Self {
            settled,
            retry_outcome: Mutex::new(RetryRenewalOutcome::NothingToRetry),
        }
    }
}

#[async_trait(?Send)]
impl StorageConnector for SettledCredentialsConnector {
    fn authorization(&self) -> Option<&dyn Authorization> {
        Some(self)
    }

    async fn connect(&self) -> Result<Box<dyn Storage>, ConnectStorageError> {
        Ok(Box::new(super::NoOpStorage))
    }
}

#[async_trait(?Send)]
impl Authorization for SettledCredentialsConnector {
    fn cancel(&self, _attempt: AuthorizationAttempt) {}

    fn retry_renewal(&self) -> RetryRenewalOutcome {
        *self.retry_outcome.lock().expect("retry lock")
    }

    async fn settle_renewal(&self) {
        self.settled.store(true, Ordering::Relaxed);
    }

    fn credential_snapshot(
        &self,
        after_generation: u64,
    ) -> Option<CredentialUpdate> {
        (self.settled.load(Ordering::Relaxed) && after_generation == 0).then(
            || CredentialUpdate {
                generation: 1,
                storage_type: "onedrive",
                fields: vec![CredentialEdit {
                    path: &["refresh_token"],
                    value: Some("rotated".into()),
                }],
            },
        )
    }

    async fn wait_for_update(&self, after_generation: u64) -> u64 {
        if self.settled.load(Ordering::Relaxed) && after_generation == 0 {
            return 1;
        }
        futures::future::pending().await
    }
}

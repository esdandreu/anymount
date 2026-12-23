use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use async_trait::async_trait;

use crate::domain::{
    Authorization, AuthorizationAttempt, AuthorizationError,
    ConnectStorageError, CredentialEdit, CredentialUpdate, Storage,
    StorageConnector,
};

#[derive(Debug, Default)]
pub struct SettledCredentialsConnector {
    settled: Arc<AtomicBool>,
    pub authorization_failed: AtomicBool,
}

impl SettledCredentialsConnector {
    pub fn new(settled: Arc<AtomicBool>) -> Self {
        Self {
            settled,
            authorization_failed: AtomicBool::new(false),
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
    fn authorization_error(&self) -> Option<AuthorizationError> {
        self.authorization_failed
            .load(Ordering::Relaxed)
            .then_some(AuthorizationError::Temporary)
    }

    fn cancel(&self, _attempt: AuthorizationAttempt) {}

    fn retry_renewal(&self) -> bool {
        false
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

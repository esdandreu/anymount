use crate::drivers::OwnershipGuard;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::sync::Mutex;
use tokio::sync::watch;

use super::mocks::NoOpStorage;
use crate::{
    domain::{
        Authorization, AuthorizationAttempt, AuthorizationError,
        ConnectStorageError, CredentialEdit, CredentialUpdate,
        DeviceAuthorization, DeviceAuthorizationFlow, Storage, StorageConfig,
        StorageConnector,
    },
    storages::StorageProvider,
};

#[derive(Clone, Deserialize, Serialize)]
pub struct FixtureStorageConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    endpoint: Option<String>,
    bucket: String,
    username: String,
    password: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    retired_code: Option<String>,
}

#[typetag::serde(name = "test")]
impl StorageConfig for FixtureStorageConfig {}

inventory::submit! {
    crate::storages::StorageAdapter::new::<FixtureStorageConfig>()
}

impl StorageProvider for FixtureStorageConfig {
    fn create_connector(
        &self,
        _identity: String,
        _ownership: Option<OwnershipGuard>,
    ) -> Result<std::rc::Rc<dyn StorageConnector>, AuthorizationError> {
        Ok(std::rc::Rc::new(FixtureStorageConnector {
            saved: self.clone(),
            generation: watch::channel(0).0,
            attempts: Mutex::new(DeviceAttempts::default()),
        }))
    }
}

struct FixtureStorageConnector {
    saved: FixtureStorageConfig,
    generation: watch::Sender<u64>,
    attempts: Mutex<DeviceAttempts>,
}

#[derive(Default)]
struct DeviceAttempts {
    last: u64,
    active: Option<AuthorizationAttempt>,
}

#[async_trait(?Send)]
impl StorageConnector for FixtureStorageConnector {
    fn authorization(&self) -> Option<&dyn Authorization> {
        Some(self)
    }

    async fn connect(&self) -> Result<Box<dyn Storage>, ConnectStorageError> {
        if self.saved.password.is_empty() && *self.generation.borrow() == 0 {
            return Err(ConnectStorageError::NotAuthenticated { kind: "test" });
        }
        Ok(Box::new(NoOpStorage))
    }
}

#[async_trait(?Send)]
impl DeviceAuthorizationFlow for FixtureStorageConnector {
    async fn begin_device(
        &self,
    ) -> Result<DeviceAuthorization, AuthorizationError> {
        let mut attempts = self.attempts.lock().expect("device attempts");
        attempts.last += 1;
        let attempt = AuthorizationAttempt::new(attempts.last);
        attempts.active = Some(attempt);
        Ok(DeviceAuthorization {
            attempt,
            verification_uri: "https://fixture.example/device".to_owned(),
            user_code: "test-code".to_owned(),
            verification_uri_complete: None,
            expires_at: 2_000_000_000,
        })
    }

    async fn poll_device(
        &self,
        attempt: AuthorizationAttempt,
    ) -> Result<(), AuthorizationError> {
        let mut attempts = self.attempts.lock().expect("device attempts");
        if attempts.active != Some(attempt) {
            return Err(AuthorizationError::Cancelled);
        }
        attempts.active = None;
        self.generation.send_modify(|generation| *generation += 1);
        Ok(())
    }
}

#[async_trait(?Send)]
impl Authorization for FixtureStorageConnector {
    fn device(&self) -> Option<&dyn DeviceAuthorizationFlow> {
        Some(self)
    }

    fn cancel(&self, attempt: AuthorizationAttempt) {
        let mut attempts = self.attempts.lock().expect("device attempts");
        if attempts.active == Some(attempt) {
            attempts.active = None;
        }
    }

    async fn settle_renewal(&self) {}

    fn retry_renewal(&self) -> bool {
        false
    }

    fn credential_snapshot(
        &self,
        after_generation: u64,
    ) -> Option<CredentialUpdate> {
        let generation = *self.generation.borrow();
        if generation <= after_generation {
            return None;
        }
        Some(CredentialUpdate {
            generation,
            storage_type: "test",
            fields: vec![
                CredentialEdit {
                    path: &["password"],
                    value: Some("rotated-password".into()),
                },
                CredentialEdit {
                    path: &["retired_code"],
                    value: None,
                },
            ],
        })
    }

    async fn wait_for_update(&self, after_generation: u64) -> u64 {
        let mut receiver = self.generation.subscribe();
        let generation = *receiver
            .wait_for(|current| *current > after_generation)
            .await
            .expect("fixture session retains sender");
        generation
    }
}

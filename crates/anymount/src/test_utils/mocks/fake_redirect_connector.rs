use super::FakeStorage;
use crate::domain::{
    AccessMode, Authorization, AuthorizationAttempt, AuthorizationError,
    ConnectStorageError, CredentialUpdate, RedirectAuthorization,
    RedirectAuthorizationFlow, Storage, StorageConnector,
};
use async_trait::async_trait;
use futures::future::LocalBoxFuture;
use futures::task::AtomicWaker;
use std::{cell::Cell, future::poll_fn, rc::Rc, task::Poll};

const KIND: &str = "test-redirect";

#[derive(Default)]
pub struct FakeRedirectConnector {
    storage: FakeStorage,
    sequence: Rc<Cell<u64>>,
    requested_mode: Rc<Cell<Option<AccessMode>>>,
    active: Cell<Option<AuthorizationAttempt>>,
    signed_in: Cell<bool>,
    update: AtomicWaker,
}

impl FakeRedirectConnector {
    pub fn new_session(&self) -> Self {
        Self {
            storage: self.storage.clone(),
            sequence: self.sequence.clone(),
            requested_mode: self.requested_mode.clone(),
            active: Cell::new(None),
            signed_in: Cell::new(false),
            update: AtomicWaker::new(),
        }
    }

    pub fn requested_mode(&self) -> Option<AccessMode> {
        self.requested_mode.get()
    }
}

#[async_trait(?Send)]
impl StorageConnector for FakeRedirectConnector {
    async fn connect(&self) -> Result<Box<dyn Storage>, ConnectStorageError> {
        if !self.signed_in.get() {
            return Err(ConnectStorageError::NotAuthenticated { kind: KIND });
        }
        self.storage.connect().await
    }

    fn authorization(&self) -> Option<&dyn Authorization> {
        Some(self)
    }
}

#[async_trait(?Send)]
impl Authorization for FakeRedirectConnector {
    fn redirect(&self) -> Option<&dyn RedirectAuthorizationFlow> {
        Some(self)
    }

    fn cancel(&self, attempt: AuthorizationAttempt) {
        if self.active.get() == Some(attempt) {
            self.active.set(None);
        }
    }

    fn retry_renewal(&self) -> bool {
        false
    }

    async fn settle_renewal(&self) {}

    fn credential_snapshot(
        &self,
        after_generation: u64,
    ) -> Option<CredentialUpdate> {
        (after_generation == 0 && self.signed_in.get()).then(|| {
            CredentialUpdate {
                generation: 1,
                storage_type: KIND,
                fields: Vec::new(),
            }
        })
    }

    async fn wait_for_update(&self, after_generation: u64) -> u64 {
        poll_fn(|cx| {
            self.update.register(cx.waker());
            if after_generation == 0 && self.signed_in.get() {
                Poll::Ready(1)
            } else {
                Poll::Pending
            }
        })
        .await
    }
}

#[async_trait(?Send)]
impl RedirectAuthorizationFlow for FakeRedirectConnector {
    async fn begin_redirect(
        &self,
        redirect_uri: &str,
        mode: AccessMode,
    ) -> Result<RedirectAuthorization, AuthorizationError> {
        self.requested_mode.set(Some(mode));
        let id = self.sequence.get() + 1;
        self.sequence.set(id);
        let attempt = AuthorizationAttempt::new(id);
        self.active.set(Some(attempt));
        Ok(RedirectAuthorization {
            attempt,
            authorization_url: format!("{redirect_uri}?attempt={id}"),
            continuation: id.to_string(),
            expires_at: u64::MAX,
        })
    }

    fn resume_redirect(
        &self,
        continuation: &str,
        _mode: AccessMode,
    ) -> Result<AuthorizationAttempt, AuthorizationError> {
        let id = continuation
            .parse()
            .map_err(|_| AuthorizationError::InvalidCallback)?;
        let attempt = AuthorizationAttempt::new(id);
        self.active.set(Some(attempt));
        Ok(attempt)
    }

    fn claim_redirect(
        &self,
        callback: &str,
    ) -> Result<
        LocalBoxFuture<'_, Result<(), AuthorizationError>>,
        AuthorizationError,
    > {
        let attempt = callback
            .split_once("?attempt=")
            .and_then(|(_, id)| id.parse().ok())
            .map(AuthorizationAttempt::new)
            .ok_or(AuthorizationError::InvalidCallback)?;
        if self.active.get() != Some(attempt) {
            return Err(AuthorizationError::InvalidCallback);
        }
        self.active.set(None);
        Ok(Box::pin(async move {
            self.signed_in.set(true);
            self.update.wake();
            Ok(())
        }))
    }
}

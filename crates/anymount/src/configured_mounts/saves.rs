use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use futures::{
    StreamExt,
    channel::{mpsc, oneshot},
    future::{FutureExt, LocalBoxFuture},
    select_biased,
};

use crate::{
    config_repositories::CredentialBinding,
    domain::{
        Authorization, AuthorizationError, ConfigUpdateError,
        ConnectorObservation, ConnectorObserver, CredentialUpdate,
        StorageConnector,
    },
};

#[derive(Debug, thiserror::Error)]
pub enum SaveError {
    #[error("credential observer was lost")]
    ObserverLost,
    #[error(transparent)]
    Repository(#[from] ConfigUpdateError),
}

#[derive(Default)]
struct Status {
    pending: bool,
    authorization_error: Option<AuthorizationError>,
    unconfirmed: bool,
    conflict: bool,
}

type SaveFuture =
    LocalBoxFuture<'static, (CredentialUpdate, Result<(), ConfigUpdateError>)>;
type Timer = fn(Duration) -> LocalBoxFuture<'static, ()>;

enum Started {
    NoAuth,
    Watching,
}
enum Request {
    Renewal(oneshot::Sender<bool>),
    Status(oneshot::Sender<Option<AuthorizationError>>),
}

pub struct CredentialSaves {
    binding: Arc<dyn CredentialBinding>,
    started: Option<oneshot::Receiver<Started>>,
    final_snapshot: Option<oneshot::Receiver<Option<CredentialUpdate>>>,
    final_update: Option<CredentialUpdate>,
    saving: Option<SaveFuture>,
    final_received: bool,
    observer_lost: bool,
    requests: mpsc::UnboundedSender<Request>,
    status: Arc<Mutex<Status>>,
}

impl CredentialSaves {
    pub fn attach(
        binding: Arc<dyn CredentialBinding>,
    ) -> (Self, ConnectorObservation) {
        let (start_tx, start_rx) = oneshot::channel();
        let (final_tx, final_rx) = oneshot::channel();
        let (requests, receiver) = mpsc::unbounded();
        let status = Arc::new(Mutex::new(Status::default()));
        let observer = Observer {
            binding: Arc::clone(&binding),
            started: start_tx,
            final_snapshot: final_tx,
            requests: receiver,
            guard: ObserverGuard {
                status: Arc::clone(&status),
                finalized: false,
            },
        };
        (
            Self {
                binding,
                started: Some(start_rx),
                final_snapshot: Some(final_rx),
                final_update: None,
                saving: None,
                final_received: false,
                observer_lost: false,
                requests,
                status,
            },
            ConnectorObservation::new(observer),
        )
    }

    pub async fn check_started(&mut self) -> Result<(), SaveError> {
        if self.observer_lost {
            return Err(SaveError::ObserverLost);
        }
        if let Some(started) = &mut self.started {
            let result = started.await;
            self.started = None;
            if result.is_err() {
                self.observer_lost = true;
                return Err(SaveError::ObserverLost);
            }
        }
        Ok(())
    }

    pub async fn started_for_failed_open(&mut self) -> bool {
        if let Some(started) = &mut self.started {
            let result = started.await.is_ok();
            self.started = None;
            return result;
        }
        true
    }

    pub fn final_confirmed(&self) -> bool {
        self.final_received
    }

    pub fn pending(&self) -> bool {
        let status = self.status.lock().expect("status lock");
        status.pending
            || status.unconfirmed
            || self.observer_lost
            || self.final_update.is_some()
            || self.saving.is_some()
    }

    pub fn authorization_error(&self) -> Option<AuthorizationError> {
        self.status.lock().expect("status lock").authorization_error
    }

    pub async fn refresh_status(&self) -> Option<AuthorizationError> {
        let (reply, result) = oneshot::channel();
        if self.requests.unbounded_send(Request::Status(reply)).is_ok() {
            if let Ok(error) = result.await {
                return error;
            }
        }
        self.authorization_error()
    }

    pub async fn retry_renewal(&self) -> bool {
        let (reply, result) = oneshot::channel();
        self.requests
            .unbounded_send(Request::Renewal(reply))
            .is_ok()
            && result.await.unwrap_or(false)
    }

    async fn receive_final(&mut self) -> Result<(), SaveError> {
        if self.observer_lost {
            return Err(SaveError::ObserverLost);
        }
        if !self.final_received {
            let receiver = self
                .final_snapshot
                .as_mut()
                .ok_or(SaveError::ObserverLost)?;
            let result = receiver.await;
            self.final_snapshot = None;
            match result {
                Ok(update) => self.final_update = update,
                Err(_) => {
                    self.observer_lost = true;
                    return Err(SaveError::ObserverLost);
                }
            }
            self.final_received = true;
        }
        Ok(())
    }

    async fn complete_save(&mut self) -> Result<(), SaveError> {
        if let Some(save) = &mut self.saving {
            let (update, result) = save.await;
            self.saving = None;
            if let Err(error) = result {
                if matches!(error, ConfigUpdateError::Conflict) {
                    self.status.lock().expect("status lock").conflict = true;
                }
                self.final_update = Some(update);
                return Err(SaveError::Repository(error));
            }
        }
        Ok(())
    }

    pub async fn finish(&mut self) -> Result<(), SaveError> {
        self.receive_final().await?;
        self.complete_save().await?;
        if self.status.lock().expect("status lock").conflict {
            return Err(SaveError::Repository(ConfigUpdateError::Conflict));
        }
        if let Some(update) = self.final_update.take() {
            let binding = Arc::clone(&self.binding);
            self.saving = Some(
                async move {
                    let result = binding.save(&update).await;
                    (update, result)
                }
                .boxed_local(),
            );
            self.complete_save().await?;
        }
        let mut status = self.status.lock().expect("status lock");
        status.pending = false;
        status.unconfirmed = false;
        Ok(())
    }

    pub async fn abandon(&mut self) -> Result<(), SaveError> {
        let final_result = self.receive_final().await;
        let _ = self.complete_save().await;
        self.final_update = None;
        let mut status = self.status.lock().expect("status lock");
        status.pending = false;
        status.unconfirmed = false;
        self.observer_lost = false;
        match final_result {
            Ok(()) | Err(SaveError::ObserverLost) => Ok(()),
            Err(error) => Err(error),
        }
    }
}

struct Observer {
    binding: Arc<dyn CredentialBinding>,
    started: oneshot::Sender<Started>,
    final_snapshot: oneshot::Sender<Option<CredentialUpdate>>,
    requests: mpsc::UnboundedReceiver<Request>,
    guard: ObserverGuard,
}

struct ObserverGuard {
    status: Arc<Mutex<Status>>,
    finalized: bool,
}

impl Drop for ObserverGuard {
    fn drop(&mut self) {
        if !self.finalized {
            self.status.lock().expect("status lock").unconfirmed = true;
        }
    }
}

fn handle_request(
    request: Request,
    auth: &dyn Authorization,
    status: &Mutex<Status>,
) {
    match request {
        Request::Renewal(reply) => {
            let _ = reply.send(auth.retry_renewal());
        }
        Request::Status(reply) => {
            let error = auth.authorization_error();
            status.lock().expect("status lock").authorization_error = error;
            let _ = reply.send(error);
        }
    }
}

#[async_trait(?Send)]
impl ConnectorObserver for Observer {
    async fn observe(
        self: Box<Self>,
        connector: &dyn StorageConnector,
        stopped: oneshot::Receiver<()>,
    ) {
        self.observe_with_timer(connector, stopped, |_| {
            Box::pin(futures::future::pending())
        })
        .await;
    }

    async fn observe_with_timer(
        self: Box<Self>,
        connector: &dyn StorageConnector,
        stopped: oneshot::Receiver<()>,
        timer: Timer,
    ) {
        let Self {
            binding,
            started,
            final_snapshot,
            mut requests,
            mut guard,
        } = *self;
        let status = Arc::clone(&guard.status);
        let auth = connector.authorization();
        let _ = started.send(if auth.is_some() {
            Started::Watching
        } else {
            Started::NoAuth
        });
        let Some(auth) = auth else {
            drop(requests);
            if stopped.await.is_ok() {
                status.lock().expect("status lock").unconfirmed = true;
                let _ = final_snapshot.send(None);
                guard.finalized = true;
            }
            return;
        };
        let mut stopped = stopped.fuse();
        let mut saved = 0;
        let mut backoff = Duration::from_millis(100);
        let mut retry = false;
        let mut conflict = false;
        loop {
            {
                let mut state = status.lock().expect("status lock");
                state.authorization_error = auth.authorization_error();
                state.pending = auth.credential_snapshot(saved).is_some();
            }
            if !retry {
                if let Some(update) = auth.credential_snapshot(saved) {
                    let save = binding.save(&update).fuse();
                    futures::pin_mut!(save);
                    let result = loop {
                        select_biased! {
                            result = save => break result,
                            request = requests.next() => match request {
                                Some(request) => handle_request(request, auth, &status),
                                None => return,
                            },
                        }
                    };
                    match result {
                        Ok(()) => {
                            saved = update.generation;
                            backoff = Duration::from_millis(100);
                            continue;
                        }
                        Err(ConfigUpdateError::Conflict) => {
                            status.lock().expect("status lock").conflict = true;
                            retry = true;
                            conflict = true;
                        }
                        Err(_) => {
                            retry = true;
                        }
                    }
                }
            }
            let wait = async move {
                if conflict {
                    futures::future::pending().await
                } else if retry {
                    timer(backoff).await;
                } else {
                    auth.wait_for_update(saved).await;
                }
            }
            .fuse();
            futures::pin_mut!(wait);
            select_biased! {
                result = stopped => {
                    if result.is_ok() {
                        status.lock().expect("status lock").unconfirmed = true;
                        auth.settle_renewal().await;
                        let update = auth.credential_snapshot(saved);
                        status.lock().expect("status lock").pending = update.is_some();
                        let _ = final_snapshot.send(update);
                        guard.finalized = true;
                    }
                    return;
                },
                request = requests.next() => {
                    if let Some(request) = request { handle_request(request, auth, &status); }
                    else { return; }
                },
                () = wait => {
                    if retry { backoff = (backoff * 2).min(Duration::from_secs(5)); retry = false; }
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::mocks::{
        EmptyStorageConfig, FakeCredentialBinding, SettledCredentialsConnector,
    };
    use std::sync::atomic::Ordering;

    #[test]
    fn no_auth_acknowledges_start_and_drain() {
        futures::executor::block_on(async {
            let binding = Arc::new(FakeCredentialBinding::default());
            let (mut saves, observer) = CredentialSaves::attach(binding);
            let (stop, stopped) = oneshot::channel();
            let connector = EmptyStorageConfig;
            let observation = observer.observe(&connector, stopped);
            let host = async {
                saves.check_started().await.expect("observer started");
                assert!(!saves.retry_renewal().await);
                stop.send(()).expect("drain");
                saves.finish().await.expect("no credentials");
                assert!(!saves.pending());
            };
            futures::join!(observation, host);
        });
    }

    #[test]
    fn dropped_observer_is_not_a_clean_stop() {
        futures::executor::block_on(async {
            let (mut saves, observer) = CredentialSaves::attach(Arc::new(
                FakeCredentialBinding::default(),
            ));
            drop(observer);
            assert!(saves.pending());
            assert!(matches!(
                saves.check_started().await,
                Err(SaveError::ObserverLost)
            ));
            assert!(matches!(
                saves.finish().await,
                Err(SaveError::ObserverLost)
            ));
            saves.abandon().await.expect("explicit abandonment");
            assert!(!saves.pending());
        });
    }

    #[test]
    fn refresh_reports_error_without_credential_update() {
        futures::executor::block_on(async {
            let (mut saves, observer) = CredentialSaves::attach(Arc::new(
                FakeCredentialBinding::default(),
            ));
            let (stop, stopped) = oneshot::channel();
            let connector = SettledCredentialsConnector::default();
            let observation = observer.observe(&connector, stopped);
            let host = async {
                saves.check_started().await.expect("observer started");
                assert_eq!(saves.refresh_status().await, None);
                connector.authorization_failed.store(true, Ordering::SeqCst);
                assert_eq!(
                    saves.refresh_status().await,
                    Some(AuthorizationError::Temporary)
                );
                assert_eq!(
                    saves.authorization_error(),
                    Some(AuthorizationError::Temporary)
                );
                stop.send(()).expect("drain");
                saves.finish().await.expect("save final credentials");
            };
            futures::join!(observation, host);
        });
    }

    #[test]
    fn conflict_is_not_retried_during_finalization() {
        futures::executor::block_on(async {
            let binding = Arc::new(FakeCredentialBinding::default());
            binding.conflict.store(true, Ordering::SeqCst);
            let (mut saves, observer) =
                CredentialSaves::attach(binding.clone());
            let (stop, stopped) = oneshot::channel();
            let connector = SettledCredentialsConnector::new(Arc::new(
                std::sync::atomic::AtomicBool::new(true),
            ));
            let observation = observer.observe(&connector, stopped);
            let host = async {
                saves.check_started().await.expect("observer started");
                stop.send(()).expect("drain");
                assert!(matches!(
                    saves.finish().await,
                    Err(SaveError::Repository(ConfigUpdateError::Conflict))
                ));
                assert!(matches!(
                    saves.finish().await,
                    Err(SaveError::Repository(ConfigUpdateError::Conflict))
                ));
                assert!(saves.pending());
                assert_eq!(binding.attempts.load(Ordering::SeqCst), 1);
                saves.abandon().await.expect("abandon conflict");
            };
            futures::join!(observation, host);
        });
    }

    #[test]
    fn final_snapshot_survives_failure_and_cancelled_wait() {
        futures::executor::block_on(async {
            let binding = Arc::new(FakeCredentialBinding::default());
            binding.fail.store(true, Ordering::SeqCst);
            let (mut saves, observer) =
                CredentialSaves::attach(binding.clone());
            let (stop, stopped) = oneshot::channel();
            let connector = SettledCredentialsConnector::default();
            let observation = observer.observe(&connector, stopped);
            let host = async {
                saves.check_started().await.expect("observer started");
                stop.send(()).expect("drain");
                assert!(matches!(
                    saves.finish().await,
                    Err(SaveError::Repository(ConfigUpdateError::Failed))
                ));
                assert!(saves.pending());
                binding.fail.store(false, Ordering::SeqCst);
                let (release, gate) = oneshot::channel();
                *binding.gate.lock().expect("gate lock") = Some(gate);
                {
                    let finish = saves.finish();
                    futures::pin_mut!(finish);
                    assert!(futures::poll!(finish).is_pending());
                }
                release.send(()).expect("release save");
                saves.finish().await.expect("resume save");
                assert_eq!(
                    *binding.generations.lock().expect("generations lock"),
                    vec![1]
                );
                assert!(!saves.pending());
            };
            futures::join!(observation, host);
        });
    }
}

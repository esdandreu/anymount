use std::{
    fmt,
    sync::{Arc, mpsc as sync_channel},
    time::Duration,
};

use async_trait::async_trait;
use futures::channel::oneshot;
use tokio::sync::{mpsc, watch};

use crate::{
    Config, ConfigRepository, ConfigUpdateError, MountError,
    domain::{
        Authorization, ConnectMountError, ConnectorObservation,
        ConnectorObserver, DisconnectMountError, Mount, StorageConnector,
        UnregisterMountError,
    },
    drivers::init_driver,
};

type SessionRepository = dyn ConfigRepository + Send + Sync;

/// Holds a configured mount and reports its final credential save.
pub struct ConnectedMount {
    mount: Option<Box<dyn Mount>>,
    disconnected: bool,
    saves: Option<CredentialSaves>,
}

impl fmt::Debug for ConnectedMount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectedMount")
            .field("disconnected", &self.disconnected)
            .finish_non_exhaustive()
    }
}

impl ConnectedMount {
    /// Connects a configured mount and watches its authorization for changes.
    ///
    /// # Errors
    ///
    /// Returns driver selection, mount registration, or connection errors.
    pub async fn connect(
        config: &Config,
        repository: Arc<dyn ConfigRepository + Send + Sync>,
    ) -> Result<Self, ConnectError> {
        let driver =
            init_driver(config.driver.as_deref()).map_err(MountError::from)?;
        let (saves, observer) =
            CredentialSaves::attach(repository, config.mount.name.clone());
        let mount = driver
            .mount_with_observer(
                &config.mount,
                ConnectorObservation::new(observer),
            )
            .await
            .map_err(MountError::from)?;
        if !mount.is_connected() {
            mount.connect().await?;
        }
        Ok(Self {
            mount: Some(mount),
            disconnected: false,
            saves: Some(saves),
        })
    }

    /// Reports whether the driver is still connected.
    pub fn is_connected(&self) -> bool {
        !self.disconnected
            && self
                .mount
                .as_ref()
                .is_some_and(|mount| mount.is_connected())
    }

    /// Allows the next request to retry a temporary credential renewal failure.
    pub fn retry_renewal(&self) -> bool {
        self.is_connected()
            && self
                .saves
                .as_ref()
                .is_some_and(CredentialSaves::retry_renewal)
    }

    /// Stops native requests and drains pending credential saves.
    ///
    /// # Errors
    ///
    /// Returns a disconnect or credential save error. The operation can be retried.
    pub async fn disconnect(&mut self) -> Result<(), DisconnectError> {
        if !self.disconnected {
            if let Some(mount) = &self.mount {
                mount.disconnect().await?;
            }
            self.disconnected = true;
        }
        self.finish().await?;
        Ok(())
    }

    /// Removes the registration and drains pending credential saves.
    ///
    /// # Errors
    ///
    /// Returns an unregister or credential save error. The operation can be retried.
    pub async fn unregister(&mut self) -> Result<(), UnregisterError> {
        if let Some(mount) = &self.mount {
            mount.unregister().await?;
            self.mount.take();
        }
        self.disconnected = true;
        self.finish().await?;
        Ok(())
    }

    async fn finish(&mut self) -> Result<(), ConfigUpdateError> {
        if let Some(saves) = &mut self.saves {
            saves.finish().await?;
            self.saves.take();
        }
        Ok(())
    }
}

/// Disconnects every mount, retaining failed mounts for retry.
///
/// # Errors
///
/// Returns the first disconnect error.
pub async fn disconnect_all(
    mounts: &mut Vec<ConnectedMount>,
) -> Result<(), DisconnectError> {
    let mut result = Ok(());
    let mut index = 0;
    while index < mounts.len() {
        match mounts[index].disconnect().await {
            Ok(()) => {
                mounts.remove(index);
            }
            Err(error) => {
                tracing::warn!(%error, "could not disconnect mount");
                if result.is_ok() {
                    result = Err(error);
                }
                index += 1;
            }
        }
    }
    result
}

/// An error disconnecting a mount or saving its credentials.
#[derive(Debug, thiserror::Error)]
pub enum DisconnectError {
    #[error(transparent)]
    Mount(#[from] DisconnectMountError),
    #[error(transparent)]
    Save(#[from] ConfigUpdateError),
}

/// An error unregistering a mount or saving its credentials.
#[derive(Debug, thiserror::Error)]
pub enum UnregisterError {
    #[error(transparent)]
    Mount(#[from] UnregisterMountError),
    #[error(transparent)]
    Save(#[from] ConfigUpdateError),
}

/// An error creating or connecting a configured mount.
#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    #[error(transparent)]
    Mount(#[from] MountError),
    #[error(transparent)]
    Connect(#[from] ConnectMountError),
}

#[derive(Clone, Copy)]
enum SaveState {
    Inactive,
    Watching,
    FinalAttempt(Result<(), ConfigUpdateError>),
}

struct CredentialSaves {
    renewal: mpsc::UnboundedSender<sync_channel::SyncSender<bool>>,
    status: watch::Receiver<SaveState>,
}

impl CredentialSaves {
    fn attach(
        repository: Arc<SessionRepository>,
        name: String,
    ) -> (Self, CredentialObserver) {
        let (renewal, requests) = mpsc::unbounded_channel();
        let (saved, status) = watch::channel(SaveState::Inactive);
        (
            Self { renewal, status },
            CredentialObserver {
                repository,
                name,
                requests,
                saved,
            },
        )
    }

    fn retry_renewal(&self) -> bool {
        if !matches!(*self.status.borrow(), SaveState::Watching) {
            return false;
        }
        let (reply, result) = sync_channel::sync_channel(1);
        self.renewal.send(reply).is_ok() && result.recv().unwrap_or_default()
    }

    async fn finish(&mut self) -> Result<(), ConfigUpdateError> {
        loop {
            let closed = self.status.changed().await.is_err();
            match *self.status.borrow_and_update() {
                SaveState::FinalAttempt(result) => return result,
                SaveState::Inactive if closed => return Ok(()),
                SaveState::Watching if closed => {
                    return Err(ConfigUpdateError::Failed);
                }
                _ => {}
            }
        }
    }
}

struct CredentialObserver {
    repository: Arc<SessionRepository>,
    name: String,
    requests: mpsc::UnboundedReceiver<sync_channel::SyncSender<bool>>,
    saved: watch::Sender<SaveState>,
}

#[async_trait(?Send)]
impl ConnectorObserver for CredentialObserver {
    async fn observe(
        self: Box<Self>,
        connector: &dyn StorageConnector,
        stopped: oneshot::Receiver<()>,
    ) {
        let Self {
            repository,
            name,
            mut requests,
            saved,
        } = *self;
        saved.send_replace(SaveState::Watching);
        if let Some(auth) = connector.authorization() {
            let updates = persist_updates(
                auth,
                repository.as_ref(),
                &name,
                &saved,
                stopped,
            );
            tokio::pin!(updates);
            loop {
                tokio::select! {
                    () = &mut updates => break,
                    Some(reply) = requests.recv() => {
                        let _ = reply.send(auth.retry_renewal());
                    }
                }
            }
        } else {
            drop(requests);
            let _ = stopped.await;
        }
        saved.send_replace(SaveState::FinalAttempt(Ok(())));
    }
}

async fn persist_updates(
    auth: &dyn Authorization,
    repository: &SessionRepository,
    name: &str,
    final_save: &watch::Sender<SaveState>,
    mut stopped: oneshot::Receiver<()>,
) {
    // Retry promptly at first, but bound the write rate during a long outage.
    const INITIAL_BACKOFF: Duration = Duration::from_millis(100);
    const MAX_BACKOFF: Duration = Duration::from_secs(5);
    let mut drained = false;
    let mut saved = 0;
    let mut backoff = INITIAL_BACKOFF;
    loop {
        if !drained && !matches!(stopped.try_recv(), Ok(None)) {
            drained = true;
            auth.settle_renewal().await;
        }
        let mut retry = None;
        if let Some(snapshot) = auth.credential_snapshot(saved) {
            let generation = snapshot.generation;
            match repository.update(name, snapshot.into()).await {
                Ok(()) => {
                    saved = generation;
                    backoff = INITIAL_BACKOFF;
                    continue;
                }
                Err(error) => {
                    tracing::warn!(%error, "credential save failed; update retained");
                    if drained
                        && final_save
                            .send(SaveState::FinalAttempt(Err(error)))
                            .is_err()
                    {
                        return;
                    }
                    retry = Some(backoff);
                    backoff = (backoff * 2).min(MAX_BACKOFF);
                }
            }
        } else if drained {
            return;
        }
        tokio::select! {
            biased;
            _ = &mut stopped, if !drained => {
                drained = true;
                auth.settle_renewal().await;
            }
            _ = final_save.closed(), if drained => return,
            _ = auth.wait_for_update(saved), if retry.is_none() => {}
            _ = async {
                if let Some(delay) = retry {
                    tokio::time::sleep(delay).await;
                }
            }, if retry.is_some() => {}
        }
    }
}

#[cfg(test)]
mod credential_save_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config_repositories::ConfigDir,
        domain::MountConfig,
        test_utils::mocks::{EmptyStorageConfig, NoOpDriverConfig},
    };

    #[tokio::test]
    async fn driver_that_ignores_observation_can_disconnect() {
        let dir = tempfile::tempdir().expect("configuration directory");
        let repository = Arc::new(ConfigDir::new(dir.path().into()));
        let config = Config {
            driver: Some(Box::new(NoOpDriverConfig)),
            mount: MountConfig {
                name: "workspace".to_owned(),
                path: dir.path().into(),
                storage: Box::new(EmptyStorageConfig),
            },
        };
        let mut mount = ConnectedMount::connect(&config, repository)
            .await
            .expect("connect without observer support");
        assert!(mount.is_connected());
        assert!(!mount.retry_renewal());
        mount
            .disconnect()
            .await
            .expect("disconnect without observation");
        assert!(!mount.is_connected());
    }

    #[tokio::test]
    async fn connector_without_authorization_declines_renewal_before_stop() {
        let dir = tempfile::tempdir().expect("configuration directory");
        let repository = Arc::new(ConfigDir::new(dir.path().into()));
        let (saves, observer) =
            CredentialSaves::attach(repository, "workspace".to_owned());
        let (stop, stopped) = oneshot::channel();
        let mut observation =
            Box::new(observer).observe(&EmptyStorageConfig, stopped);
        assert!(futures::poll!(&mut observation).is_pending());

        let retry =
            tokio::task::spawn_blocking(move || (saves.retry_renewal(), saves));
        let (retried, mut saves) =
            tokio::time::timeout(Duration::from_secs(2), retry)
                .await
                .expect("retry response before stopping")
                .expect("renewal query");
        assert!(!retried);

        stop.send(()).expect("stop observation");
        observation.await;
        saves.finish().await.expect("finish without authorization");
    }
}

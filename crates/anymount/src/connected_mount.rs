//! Hosts native mounts and persists changes to their shared credentials.

use crate::domain::{
    Authorization, AuthorizationError, ConfigRecordId, ConfigRepository,
    ConnectMountError, DisconnectMountError, LoadedConfig, Mount,
    SaveCredentialsError, StorageConnector, UnregisterMountError,
};
use std::{io, sync::Arc, thread, time::Duration};
use tokio::sync::{mpsc, oneshot};

/// A native connection with its host-owned credential watcher.
pub struct ConnectedMount {
    // Stop native requests before the watcher's final snapshot, even on drop.
    mount: Option<Box<dyn Mount>>,
    disconnected: bool,
    watch: Option<CredentialWatch>,
    record_id: Option<Arc<ConfigRecordId>>,
}

impl ConnectedMount {
    /// Connects a configured mount and watches its authorization for changes.
    ///
    /// # Errors
    ///
    /// Returns watcher startup, mount registration, or connection errors.
    pub async fn connect(
        record: &LoadedConfig,
        repository: Arc<dyn ConfigRepository>,
    ) -> Result<Self, ConnectError> {
        record.ensure_mount_ownership()?;
        let driver = record.create_driver().map_err(crate::MountError::from)?;
        let (connector, watch) =
            match (record.record_id(), record.connector().authorization()) {
                (Some(id), Some(_)) => {
                    let (guard, callbacks_stopped) = oneshot::channel::<()>();
                    let watch = CredentialWatch::start(
                        Arc::clone(record.connector()),
                        repository,
                        Arc::clone(id),
                        callbacks_stopped,
                    )?;
                    (
                        crate::config_dir::connector_with_guard(record, guard),
                        Some(watch),
                    )
                }
                _ => (Arc::clone(record.connector()), None),
            };
        let mount = driver
            .mount(&record.metadata(), connector)
            .await
            .map_err(crate::MountError::from)?;
        if !mount.is_connected() {
            mount.connect().await?;
        }
        Ok(Self {
            mount: Some(mount),
            disconnected: false,
            watch,
            record_id: record.record_id().cloned(),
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

    /// Reports the latest credential renewal failure without starting a request.
    pub fn authorization_error(&self) -> Option<AuthorizationError> {
        self.watch
            .as_ref()?
            .connector
            .authorization()?
            .renewal_error()
    }

    /// Allows the next request to retry a temporary credential renewal failure.
    pub fn retry_renewal(&self) -> bool {
        self.is_connected()
            && self
                .watch
                .as_ref()
                .and_then(|watch| watch.connector.authorization())
                .is_some_and(Authorization::retry_renewal)
    }

    /// Stops native requests and drains pending credential saves.
    ///
    /// The record remains owned while this handle can unregister the mount.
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
        self.record_id.take();
        Ok(())
    }

    async fn finish(&mut self) -> Result<(), SaveCredentialsError> {
        if let Some(watch) = &mut self.watch {
            watch.finish().await?;
            self.watch.take();
        }
        Ok(())
    }
}

/// Disconnects every mount, retaining failed owners for retry.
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

#[derive(Debug, thiserror::Error)]
pub enum DisconnectError {
    #[error(transparent)]
    Mount(#[from] DisconnectMountError),
    #[error(transparent)]
    Save(#[from] SaveCredentialsError),
}

#[derive(Debug, thiserror::Error)]
pub enum UnregisterError {
    #[error(transparent)]
    Mount(#[from] UnregisterMountError),
    #[error(transparent)]
    Save(#[from] SaveCredentialsError),
}

#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    #[error("could not start credential watcher: {0}")]
    Watch(#[from] io::Error),
    #[error(transparent)]
    Mount(#[from] crate::MountError),
    #[error(transparent)]
    Connect(#[from] ConnectMountError),
}

struct CredentialWatch {
    connector: Arc<dyn StorageConnector>,
    stop: Option<
        mpsc::UnboundedSender<
            oneshot::Sender<Result<(), SaveCredentialsError>>,
        >,
    >,
    pending: Option<oneshot::Receiver<Result<(), SaveCredentialsError>>>,
    worker: Option<thread::JoinHandle<()>>,
    cleanup: Option<tokio::task::JoinHandle<thread::Result<()>>>,
}

impl CredentialWatch {
    fn start(
        connector: Arc<dyn StorageConnector>,
        repository: Arc<dyn ConfigRepository>,
        id: Arc<ConfigRecordId>,
        callbacks_stopped: oneshot::Receiver<()>,
    ) -> io::Result<Self> {
        let (stop, stopped) = mpsc::unbounded_channel();
        let (ready, started) = std::sync::mpsc::sync_channel(1);
        let worker_connector = Arc::clone(&connector);
        let worker = thread::Builder::new()
            .name("anymount-credentials".to_owned())
            .spawn(move || {
                let runtime =
                    match tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    {
                        Ok(runtime) => runtime,
                        Err(error) => {
                            let _ = ready.send(Err(error));
                            return;
                        }
                    };
                let _ = ready.send(Ok(()));
                if let Some(auth) = worker_connector.authorization() {
                    runtime.block_on(watch(
                        auth,
                        repository.as_ref(),
                        &id,
                        stopped,
                        callbacks_stopped,
                    ));
                }
            })?;
        let watch = Self {
            connector,
            stop: Some(stop),
            pending: None,
            worker: Some(worker),
            cleanup: None,
        };
        started.recv().map_err(io::Error::other)??;
        Ok(watch)
    }

    async fn finish(&mut self) -> Result<(), SaveCredentialsError> {
        if self.cleanup.is_none() {
            if self.pending.is_none() {
                let (reply, result) = oneshot::channel();
                self.stop
                    .as_ref()
                    .ok_or(SaveCredentialsError)?
                    .send(reply)
                    .map_err(|_| SaveCredentialsError)?;
                self.pending = Some(result);
            }
            let result = self
                .pending
                .as_mut()
                .ok_or(SaveCredentialsError)?
                .await
                .map_err(|_| SaveCredentialsError);
            self.pending.take();
            result??;
            self.stop.take();
            let worker = self.worker.take().ok_or(SaveCredentialsError)?;
            self.cleanup =
                Some(tokio::task::spawn_blocking(move || worker.join()));
        }
        let result = self.cleanup.as_mut().ok_or(SaveCredentialsError)?.await;
        self.cleanup.take();
        result
            .map_err(|_| SaveCredentialsError)?
            .map_err(|_| SaveCredentialsError)
    }
}

impl Drop for CredentialWatch {
    fn drop(&mut self) {
        self.stop.take();
        self.worker.take();
    }
}

async fn watch(
    auth: &dyn Authorization,
    repository: &dyn ConfigRepository,
    id: &ConfigRecordId,
    mut stopped: mpsc::UnboundedReceiver<
        oneshot::Sender<Result<(), SaveCredentialsError>>,
    >,
    callbacks_stopped: oneshot::Receiver<()>,
) {
    const INITIAL_BACKOFF: Duration = Duration::from_millis(100);
    const MAX_BACKOFF: Duration = Duration::from_secs(5);
    let mut saved = 0;
    let mut observed = 0;
    let mut retry = None;
    let mut backoff = INITIAL_BACKOFF;
    let mut callbacks_stopped = Some(callbacks_stopped);
    loop {
        let request = tokio::select! {
            request = stopped.recv() => Some(request),
            generation = auth.wait_for_update(observed), if retry.is_none() => {
                observed = generation;
                None
            }
            _ = async { tokio::time::sleep(retry.unwrap()).await }, if retry.is_some() => None,
        };
        if request.is_some() {
            if let Some(stopped) = callbacks_stopped.take() {
                let _ = stopped.await;
            }
            auth.settle_renewal().await;
        }
        let mut result = Ok(());
        loop {
            match repository.save_credentials(id, saved).await {
                Ok(Some(generation)) => {
                    observed = observed.max(generation);
                    saved = generation;
                }
                Ok(None) => break,
                Err(error) => {
                    tracing::warn!("credential save failed; update retained");
                    result = Err(error);
                    break;
                }
            }
        }
        if let Some(request) = request {
            match request {
                Some(reply) => {
                    let success = result.is_ok();
                    let _ = reply.send(result);
                    if success {
                        return;
                    }
                }
                None => return,
            }
        }
        if result.is_err() {
            retry = Some(backoff);
            backoff = (backoff * 2).min(MAX_BACKOFF);
        } else {
            retry = None;
            backoff = INITIAL_BACKOFF;
        }
    }
}

#[cfg(test)]
mod tests;

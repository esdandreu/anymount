use crate::{
    ConfigRepository, SaveCredentialsError,
    domain::OpenConnector,
    domain::{
        Authorization, AuthorizationError, ConnectMountError,
        DisconnectMountError, Mount, RecordCredentialUpdate,
        UnregisterMountError,
    },
    loaded_config::{ConfigRecordId, LoadedConfig},
};
use futures::channel::oneshot;
use std::{
    sync::{Arc, mpsc as sync_channel},
    time::Duration,
};
use tokio::sync::{mpsc, watch};

type SessionRepository = dyn ConfigRepository<Record = LoadedConfig, RecordId = ConfigRecordId>
    + Send
    + Sync;

/// Holds a configured mount and reports its final credential save.
pub struct ConnectedMount {
    mount: Option<Box<dyn Mount>>,
    disconnected: bool,
    saves: Option<CredentialSaves>,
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
        repository: Arc<SessionRepository>,
    ) -> Result<Self, ConnectError> {
        let driver = record.create_driver().map_err(crate::MountError::from)?;
        let open = record
            .take_mount_connector()
            .map_err(crate::domain::MountError::from)
            .map_err(crate::MountError::from)?;
        let record_id = record.record_id().cloned();
        let (open, saves) = match &record_id {
            Some(id) => {
                let (open, saves) =
                    CredentialSaves::attach(open, repository, Arc::clone(id));
                (open, Some(saves))
            }
            None => (open, None),
        };
        let mount = driver
            .mount(&record.metadata(), open)
            .await
            .map_err(crate::MountError::from)?;
        if !mount.is_connected() {
            mount.connect().await?;
        }
        Ok(Self {
            mount: Some(mount),
            disconnected: false,
            saves,
            record_id,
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
        self.saves
            .as_ref()?
            .query(|auth| auth.renewal_error())
            .flatten()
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
        if let Some(saves) = &mut self.saves {
            saves.finish().await?;
            self.saves.take();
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
    #[error(transparent)]
    Mount(#[from] crate::MountError),
    #[error(transparent)]
    Connect(#[from] ConnectMountError),
}

type AuthorizationQuery = Box<dyn FnOnce(&dyn Authorization) + Send>;

struct CredentialSaves {
    query: mpsc::UnboundedSender<AuthorizationQuery>,
    final_save: watch::Receiver<Option<Result<(), SaveCredentialsError>>>,
}

impl CredentialSaves {
    fn attach(
        open: OpenConnector,
        repository: Arc<SessionRepository>,
        record: Arc<ConfigRecordId>,
    ) -> (OpenConnector, Self) {
        let (query, mut requests) =
            mpsc::unbounded_channel::<AuthorizationQuery>();
        let (saved, final_save) = watch::channel(None);
        let open = Box::new(move || {
            let mut opened = open()?;
            opened.observe = Some(Box::new(move |connector, stopped| {
                Box::pin(async move {
                    if let Some(auth) = connector.authorization() {
                        let updates = persist_updates(
                            auth,
                            repository.as_ref(),
                            &record,
                            &saved,
                            stopped,
                        );
                        tokio::pin!(updates);
                        loop {
                            tokio::select! {
                                () = &mut updates => break,
                                Some(query) = requests.recv() => query(auth),
                            }
                        }
                    } else {
                        let _ = stopped.await;
                    }
                    drop(connector);
                    drop(record);
                    saved.send_replace(Some(Ok(())));
                })
            }));
            Ok(opened)
        });
        (open, Self { query, final_save })
    }

    fn retry_renewal(&self) -> bool {
        self.query(|auth| auth.retry_renewal()).unwrap_or_default()
    }

    fn query<T: Send + 'static>(
        &self,
        query: impl FnOnce(&dyn Authorization) -> T + Send + 'static,
    ) -> Option<T> {
        let (reply, result) = sync_channel::sync_channel(1);
        self.query
            .send(Box::new(move |auth| {
                let _ = reply.send(query(auth));
            }))
            .ok()?;
        result.recv().ok()
    }
    async fn finish(&mut self) -> Result<(), SaveCredentialsError> {
        self.final_save
            .changed()
            .await
            .map_err(|_| SaveCredentialsError)?;
        self.final_save
            .borrow_and_update()
            .ok_or(SaveCredentialsError)?
    }
}

async fn persist_updates(
    auth: &dyn Authorization,
    repository: &SessionRepository,
    record: &Arc<ConfigRecordId>,
    final_save: &watch::Sender<Option<Result<(), SaveCredentialsError>>>,
    mut stopped: oneshot::Receiver<()>,
) {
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
        if let Some(update) = auth.credential_snapshot(saved) {
            let generation = update.generation;
            let update = RecordCredentialUpdate {
                record: Arc::clone(record),
                update,
            };
            match repository.save_credentials(update).await {
                Ok(_) => {
                    saved = generation;
                    backoff = INITIAL_BACKOFF;
                    continue;
                }
                Err(error) => {
                    tracing::warn!("credential save failed; update retained");
                    if drained {
                        final_save.send_replace(Some(Err(error)));
                    }
                    retry = Some(backoff);
                    backoff = (backoff * 2).min(MAX_BACKOFF);
                }
            }
        } else if drained {
            return;
        }
        tokio::select! {
            _ = &mut stopped, if !drained => {
                drained = true;
                auth.settle_renewal().await;
            }
            _ = auth.wait_for_update(saved), if retry.is_none() => {}
            _ = async { tokio::time::sleep(retry.expect("retry delay")).await }, if retry.is_some() => {}
        }
    }
}

#[cfg(test)]
mod tests;

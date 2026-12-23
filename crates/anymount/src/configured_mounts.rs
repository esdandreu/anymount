use std::{path::PathBuf, rc::Rc};

use futures::future::LocalBoxFuture;

use crate::{
    MountError,
    config_repositories::{ManagedConfigRepository, OpenConfigError},
    domain::{
        AuthorizationError, Config, ConnectMountError, DisconnectMountError,
        Mount, UnregisterMountError,
    },
    drivers::init_driver,
};

mod saves;
#[cfg(test)]
mod tests;
use saves::{CredentialSaves, SaveError};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MountId(u64);

#[derive(Clone, Debug)]
pub struct MountStatus {
    pub id: Option<MountId>,
    pub name: String,
    pub path: PathBuf,
    pub storage_type: String,
    pub is_connected: bool,
    pub is_registered: bool,
    pub save_pending: bool,
    pub authorization_error: Option<AuthorizationError>,
}

#[derive(Debug, thiserror::Error)]
pub enum ManagedMountError {
    #[error(transparent)]
    Open(#[from] OpenConfigError),
    #[error(transparent)]
    Mount(#[from] MountError),
    #[error(transparent)]
    Connect(#[from] ConnectMountError),
    #[error(transparent)]
    Disconnect(#[from] DisconnectMountError),
    #[error(transparent)]
    Unregister(#[from] UnregisterMountError),
    #[error("credential observer was lost")]
    ObserverLost,
    #[error(transparent)]
    Save(#[from] crate::ConfigUpdateError),
    #[error("mount does not exist")]
    NotFound,
    #[error("mount has unresolved cleanup or credential saves")]
    InUse,
    /// Multiple cleanup operations failed.
    #[error("{first}; additionally: {second}")]
    Cleanup {
        /// The first failure.
        first: Box<ManagedMountError>,
        /// A subsequent failure.
        second: Box<ManagedMountError>,
    },
}

impl From<SaveError> for ManagedMountError {
    fn from(error: SaveError) -> Self {
        match error {
            SaveError::ObserverLost => Self::ObserverLost,
            SaveError::Repository(error) => Self::Save(error),
        }
    }
}

type OpenFuture = LocalBoxFuture<
    'static,
    Result<
        (
            Config,
            std::sync::Arc<dyn crate::config_repositories::CredentialBinding>,
        ),
        OpenConfigError,
    >,
>;
type MountFuture = LocalBoxFuture<'static, Result<Box<dyn Mount>, MountError>>;
type Operation = LocalBoxFuture<'static, Result<(), ManagedMountError>>;

enum Opening {
    Repository(OpenFuture),
    Driver(MountFuture),
    Failed(Option<MountError>),
    Started,
}

enum Effect {
    Connect,
    Disconnect,
    Unregister,
}

struct Entry {
    id: MountId,
    name: String,
    path: PathBuf,
    storage_type: String,
    opening: Opening,
    mount: Option<Rc<dyn Mount>>,
    saves: Option<CredentialSaves>,
    operation: Option<(Effect, Operation)>,
    connected: bool,
    registered: bool,
    drained: bool,
    removing: bool,
    ready: bool,
}

pub struct ConfiguredMounts {
    repository: Rc<dyn ManagedConfigRepository>,
    entries: Vec<Entry>,
    next_id: u64,
}

impl std::fmt::Debug for ConfiguredMounts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfiguredMounts")
            .field("entries", &self.entries.len())
            .finish()
    }
}

impl ConfiguredMounts {
    pub fn new(repository: impl ManagedConfigRepository + 'static) -> Self {
        Self {
            repository: Rc::new(repository),
            entries: Vec::new(),
            next_id: 0,
        }
    }

    pub fn list(&self) -> Vec<MountStatus> {
        let mut rows = Vec::new();
        for config in self.repository.list() {
            if rows
                .iter()
                .any(|row: &MountStatus| row.name == config.mount.name)
            {
                continue;
            }
            let mut row = self
                .entries
                .iter()
                .rev()
                .find(|entry| entry.name == config.mount.name)
                .map(Entry::status)
                .unwrap_or_else(|| MountStatus {
                    id: None,
                    name: config.mount.name.clone(),
                    path: PathBuf::new(),
                    storage_type: String::new(),
                    is_connected: false,
                    is_registered: false,
                    save_pending: false,
                    authorization_error: None,
                });
            if row.path.as_os_str().is_empty() {
                row.path = config.mount.path;
            }
            if row.storage_type.is_empty() {
                row.storage_type = config.mount.storage.kind().to_owned();
            }
            rows.push(row);
        }
        for entry in self.entries.iter().rev() {
            if !rows.iter().any(|row| row.name == entry.name) {
                rows.push(entry.status());
            }
        }
        rows.sort_by(|a, b| a.name.cmp(&b.name));
        rows
    }

    pub fn status(&self, id: MountId) -> Option<MountStatus> {
        self.entries
            .iter()
            .find(|entry| entry.id == id)
            .map(Entry::status)
    }

    /// Returns the ID of an owned mount with this name.
    pub fn id_for_name(&self, name: &str) -> Option<MountId> {
        self.entries
            .iter()
            .rev()
            .find(|entry| entry.name == name)
            .map(|entry| entry.id)
    }

    /// Refreshes the authorization status of an owned mount.
    ///
    /// # Errors
    ///
    /// Returns an error if the mount does not exist.
    pub async fn refresh_status(
        &self,
        id: MountId,
    ) -> Result<MountStatus, ManagedMountError> {
        let entry = self
            .entries
            .iter()
            .find(|entry| entry.id == id)
            .ok_or(ManagedMountError::NotFound)?;
        if entry.connected {
            if let Some(saves) = &entry.saves {
                saves.refresh_status().await;
            }
        }
        Ok(entry.status())
    }

    pub async fn connect(
        &mut self,
        name: &str,
    ) -> Result<MountId, ManagedMountError> {
        let index = if let Some(index) =
            self.entries.iter().rposition(|entry| entry.name == name)
        {
            if self.entries[index].removing
                || (matches!(
                    self.entries[index].opening,
                    Opening::Failed(None)
                ) && self.entries[index].saves.is_some())
            {
                return Err(ManagedMountError::InUse);
            }
            if self.entries[index]
                .operation
                .as_ref()
                .is_some_and(|(effect, _)| !matches!(effect, Effect::Connect))
            {
                return Err(ManagedMountError::InUse);
            }
            if matches!(
                self.entries[index].opening,
                Opening::Started | Opening::Failed(None)
            ) && (self.entries[index].ready || self.entries[index].drained)
            {
                if self.entries[index].connected {
                    return Ok(self.entries[index].id);
                }
                if self.entries[index].saves.is_some()
                    || self.entries[index].operation.is_some()
                {
                    return Err(ManagedMountError::InUse);
                }
            } else {
                return self.resume_open(index).await;
            }
            self.entries.len()
        } else {
            self.entries.len()
        };
        let id = MountId(self.next_id);
        self.next_id =
            self.next_id.checked_add(1).expect("mount IDs exhausted");
        let repository = Rc::clone(&self.repository);
        let owned_name = name.to_owned();
        let open_name = owned_name.clone();
        self.entries.push(Entry {
            id,
            name: owned_name,
            path: PathBuf::new(),
            storage_type: String::new(),
            opening: Opening::Repository(Box::pin(async move {
                repository.open_credentials(&open_name).await
            })),
            mount: None,
            saves: None,
            operation: None,
            connected: false,
            registered: false,
            drained: false,
            removing: false,
            ready: false,
        });
        self.resume_open(index).await
    }

    async fn advance_open(
        &mut self,
        index: usize,
    ) -> Result<(), ManagedMountError> {
        let entry = &mut self.entries[index];
        if let Opening::Repository(future) = &mut entry.opening {
            let (config, binding) = match future.await {
                Ok(value) => value,
                Err(error) => {
                    self.entries.remove(index);
                    return Err(error.into());
                }
            };
            entry.name = config.mount.name.clone();
            entry.path = config.mount.path.clone();
            entry.storage_type = config.mount.storage.kind().to_owned();
            let driver = match init_driver(config.driver.as_deref()) {
                Ok(driver) => driver,
                Err(error) => {
                    self.entries.remove(index);
                    return Err(MountError::from(error).into());
                }
            };
            let (saves, observation) = CredentialSaves::attach(binding);
            entry.saves = Some(saves);
            entry.opening = Opening::Driver(Box::pin(async move {
                driver
                    .mount_with_observer(&config.mount, observation)
                    .await
                    .map_err(MountError::from)
            }));
        }
        if let Opening::Driver(future) = &mut entry.opening {
            match future.await {
                Ok(mount) => {
                    entry.connected = mount.is_connected();
                    entry.registered = true;
                    entry.mount = Some(Rc::from(mount));
                    entry.opening = Opening::Started;
                }
                Err(error) => entry.opening = Opening::Failed(Some(error)),
            }
        }
        if matches!(entry.opening, Opening::Failed(Some(_))) {
            let saves = entry.saves.as_mut().expect("observer attached");
            let started = saves.started_for_failed_open().await;
            let result = if started {
                let result = saves.finish().await;
                entry.drained = saves.final_confirmed();
                result
            } else {
                entry.drained = true;
                Ok(())
            };
            let Opening::Failed(error) = &mut entry.opening else {
                unreachable!()
            };
            let error =
                ManagedMountError::Mount(error.take().expect("startup error"));
            match result {
                Ok(()) => {
                    self.entries.remove(index);
                    return Err(error);
                }
                Err(failure) => {
                    return Err(combine_errors(Some(error), failure.into()));
                }
            }
        }
        Ok(())
    }

    async fn resume_open(
        &mut self,
        index: usize,
    ) -> Result<MountId, ManagedMountError> {
        self.advance_open(index).await?;
        let entry = &mut self.entries[index];
        if !entry.connected {
            entry.run(Effect::Connect).await?;
        }
        if let Some(saves) = &mut entry.saves {
            saves.check_started().await?;
        }
        entry.ready = true;
        let id = entry.id;
        let name = entry.name.clone();
        self.entries.retain(|entry| {
            entry.id == id
                || entry.name != name
                || !entry.drained
                || entry.saves.is_some()
                || entry.operation.is_some()
                || entry.removing
        });
        Ok(id)
    }

    pub async fn disconnect(
        &mut self,
        id: MountId,
    ) -> Result<(), ManagedMountError> {
        let index = self
            .entries
            .iter()
            .position(|entry| entry.id == id)
            .ok_or(ManagedMountError::NotFound)?;
        if matches!(self.entries[index].opening, Opening::Repository(_)) {
            self.entries.remove(index);
            return Ok(());
        }
        self.advance_open(index).await?;
        let removing = self.entries[index].removing;
        self.entries[index].cleanup(removing).await?;
        if removing {
            self.entries.remove(index);
        }
        Ok(())
    }

    pub async fn unregister(
        &mut self,
        id: MountId,
    ) -> Result<(), ManagedMountError> {
        let index = self
            .entries
            .iter()
            .position(|entry| entry.id == id)
            .ok_or(ManagedMountError::NotFound)?;
        if matches!(self.entries[index].opening, Opening::Repository(_)) {
            self.entries.remove(index);
            return Ok(());
        }
        self.entries[index].removing = true;
        self.advance_open(index).await?;
        self.entries[index].cleanup(true).await?;
        self.entries.remove(index);
        Ok(())
    }

    pub async fn retry_renewal(&self, id: MountId) -> bool {
        if let Some(entry) = self
            .entries
            .iter()
            .find(|entry| entry.id == id && entry.connected)
        {
            if let Some(saves) = &entry.saves {
                return saves.retry_renewal().await;
            }
        }
        false
    }

    pub async fn abandon_save(
        &mut self,
        id: MountId,
    ) -> Result<(), ManagedMountError> {
        let entry = self
            .entries
            .iter_mut()
            .find(|entry| entry.id == id)
            .ok_or(ManagedMountError::NotFound)?;
        if !entry.drained && !matches!(entry.opening, Opening::Failed(None)) {
            return Err(ManagedMountError::InUse);
        }
        if let Some(saves) = &mut entry.saves {
            saves.abandon().await?;
        }
        entry.saves = None;
        if matches!(entry.opening, Opening::Failed(None)) {
            entry.drained = true;
        }
        Ok(())
    }

    pub async fn shutdown(&mut self) -> Vec<(MountId, ManagedMountError)> {
        let ids: Vec<_> = self.entries.iter().map(|entry| entry.id).collect();
        let mut errors = Vec::new();
        for id in ids {
            if let Err(error) = self.disconnect(id).await {
                errors.push((id, error));
            }
        }
        errors
    }
}

impl Entry {
    fn status(&self) -> MountStatus {
        MountStatus {
            id: Some(self.id),
            name: self.name.clone(),
            path: self.path.clone(),
            storage_type: self.storage_type.clone(),
            is_connected: self.connected,
            is_registered: self.registered,
            save_pending: self
                .saves
                .as_ref()
                .is_some_and(CredentialSaves::pending),
            authorization_error: self
                .saves
                .as_ref()
                .and_then(CredentialSaves::authorization_error),
        }
    }

    async fn run(&mut self, effect: Effect) -> Result<(), ManagedMountError> {
        if self.operation.is_none() {
            let mount =
                Rc::clone(self.mount.as_ref().ok_or(ManagedMountError::InUse)?);
            let future: Operation = match effect {
                Effect::Connect => Box::pin(async move {
                    mount.connect().await.map_err(Into::into)
                }),
                Effect::Disconnect => Box::pin(async move {
                    mount.disconnect().await.map_err(Into::into)
                }),
                Effect::Unregister => Box::pin(async move {
                    mount.unregister().await.map_err(Into::into)
                }),
            };
            self.operation = Some((effect, future));
        }
        let (_, future) =
            self.operation.as_mut().expect("operation was installed");
        let result = future.await;
        let (effect, _) =
            self.operation.take().expect("operation was installed");
        result?;
        match effect {
            Effect::Connect => {
                self.connected = true;
                self.drained = false;
            }
            Effect::Disconnect => {
                self.connected = false;
                self.drained = true;
            }
            Effect::Unregister => {
                self.connected = false;
                self.drained = true;
                self.registered = false;
            }
        }
        Ok(())
    }

    async fn cleanup(
        &mut self,
        unregister: bool,
    ) -> Result<(), ManagedMountError> {
        let mut error = None;
        if self.operation.is_some() {
            if let Err(failure) = self.run(Effect::Disconnect).await {
                error = Some(failure);
            }
        }
        if !self.drained && error.is_none() && self.mount.is_some() {
            if let Err(failure) = self.run(Effect::Disconnect).await {
                error = Some(failure);
            }
        }
        if unregister && self.drained && self.registered {
            if let Err(failure) = self.run(Effect::Unregister).await {
                error = Some(combine_errors(error, failure));
            }
        }
        if self.drained || matches!(self.opening, Opening::Failed(None)) {
            if let Some(saves) = &mut self.saves {
                let result = saves.finish().await;
                if self.mount.is_none() {
                    self.drained = saves.final_confirmed();
                }
                match result {
                    Ok(()) => self.saves = None,
                    Err(failure) => {
                        error = Some(combine_errors(error, failure.into()))
                    }
                }
            }
        }
        match error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

fn combine_errors(
    first: Option<ManagedMountError>,
    second: ManagedMountError,
) -> ManagedMountError {
    match first {
        Some(first) => ManagedMountError::Cleanup {
            first: Box::new(first),
            second: Box::new(second),
        },
        None => second,
    }
}

use super::WriteSessionState;
use crate::domain::{
    ConnectStorageError, ConnectorContext, DirStream, ReadDirError,
    ReadFileAtError, StartWriteFileError, Storage, StorageAccess,
    StorageAccessError, StorageConfig, StorageConnector, StorageField,
    StorageKind, StoragePath, WriteFileSession,
};
use async_trait::async_trait;
use futures::{
    channel::oneshot,
    io::{AsyncWrite, AsyncWriteExt},
};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    ops::Range,
    rc::Rc,
};

#[derive(Clone, serde::Deserialize, serde::Serialize)]
struct FakeStorageConfig {
    note: String,
}

impl FakeStorageConfig {
    const KIND: StorageKind = StorageKind::new::<Self>(
        "test-memory",
        Some(&[StorageField::Text {
            key: "note",
            label: "Initial note",
            required: true,
        }]),
    );
}

inventory::submit! { FakeStorageConfig::KIND }

impl StorageConfig for FakeStorageConfig {
    fn kind(&self) -> &'static str {
        Self::KIND.kind()
    }

    fn create_connector(
        &self,
        _identity: String,
        _context: &ConnectorContext,
    ) -> Result<Box<dyn StorageConnector>, ConnectStorageError> {
        let storage = FakeStorage::default();
        storage.0.writes.borrow_mut().committed =
            Some(self.note.as_bytes().to_vec());
        Ok(Box::new(storage))
    }
}

#[derive(Clone)]
pub struct FakeStorage(pub Rc<FakeStorageState>);

#[derive(Default)]
pub struct FakeStorageState {
    pub permission: Cell<Option<bool>>,
    pub permission_requests: Cell<usize>,
    pub directories: RefCell<HashMap<StoragePath, DirStream>>,
    pub source: Cell<Option<&'static [u8]>>,
    pub read_denied: Cell<bool>,
    pub reads: Cell<usize>,
    pub start_error: Cell<Option<StartWriteFileError>>,
    pub start_gate: RefCell<Option<oneshot::Receiver<()>>>,
    pub writes: Rc<RefCell<WriteSessionState>>,
}

impl Default for FakeStorage {
    fn default() -> Self {
        Self(Rc::new(FakeStorageState {
            permission: Cell::new(Some(true)),
            ..FakeStorageState::default()
        }))
    }
}

#[async_trait(?Send)]
impl StorageAccess for FakeStorage {
    async fn check(
        &self,
        request_permission: bool,
    ) -> Result<bool, StorageAccessError> {
        let permission = self
            .0
            .permission
            .get()
            .ok_or(StorageAccessError::PermissionDenied)?;
        if !permission && request_permission {
            self.0
                .permission_requests
                .set(self.0.permission_requests.get() + 1);
            self.0.permission.set(Some(true));
        }
        Ok(permission || request_permission)
    }
}

#[async_trait(?Send)]
impl Storage for FakeStorage {
    fn access(&self) -> Option<&dyn StorageAccess> {
        Some(self)
    }

    async fn read_dir(
        &self,
        path: StoragePath,
    ) -> Result<DirStream, ReadDirError> {
        self.0
            .directories
            .borrow_mut()
            .remove(&path)
            .ok_or(ReadDirError::NotFound)
    }

    async fn read_file_at(
        &self,
        _: StoragePath,
        writer: &mut (dyn AsyncWrite + Unpin),
        range: Range<u64>,
    ) -> Result<u64, ReadFileAtError> {
        self.0.reads.set(self.0.reads.get() + 1);
        if self.0.read_denied.get() {
            return Err(ReadFileAtError::PermissionDenied);
        }
        let committed;
        let bytes = if let Some(bytes) = self.0.source.get() {
            bytes
        } else {
            committed = self.0.writes.borrow().committed.clone();
            committed.as_deref().ok_or(ReadFileAtError::NotFound)?
        };
        let start = range.start.min(bytes.len() as u64) as usize;
        let end = range.end.min(bytes.len() as u64) as usize;
        let bytes = bytes
            .get(start..end)
            .ok_or(ReadFileAtError::RangeNotSatisfiable)?;
        writer
            .write_all(bytes)
            .await
            .map_err(ReadFileAtError::Write)?;
        Ok(bytes.len() as u64)
    }

    async fn start_write_file(
        &self,
        _: StoragePath,
    ) -> Result<Box<dyn WriteFileSession + '_>, StartWriteFileError> {
        if let Some(error) = self.0.start_error.take() {
            return Err(error);
        }
        let gate = self.0.start_gate.borrow_mut().take();
        if let Some(gate) = gate {
            gate.await.expect("release fake write start");
        }
        Ok(WriteSessionState::session(&self.0.writes))
    }
}

#[async_trait(?Send)]
impl StorageConnector for FakeStorage {
    async fn connect(&self) -> Result<Box<dyn Storage>, ConnectStorageError> {
        Ok(Box::new(self.clone()))
    }
}

use crate::domain::{
    DirStream, ReadDirError, ReadFileAtError, Storage, StoragePath,
};
use futures::io::{AsyncWrite, AsyncWriteExt};
use std::{
    cell::RefCell,
    ops::Range,
    sync::{Arc, mpsc},
};
use tokio::sync::Notify;

pub struct GatedReadStorage {
    reader: RefCell<Option<mpsc::Sender<()>>>,
    release: Arc<Notify>,
}

impl GatedReadStorage {
    pub fn new(reader: mpsc::Sender<()>, release: Arc<Notify>) -> Self {
        Self {
            reader: RefCell::new(Some(reader)),
            release,
        }
    }
}

#[async_trait::async_trait(?Send)]
impl Storage for GatedReadStorage {
    async fn read_dir(
        &self,
        _: StoragePath,
    ) -> Result<DirStream, ReadDirError> {
        Ok(Box::pin(futures::stream::empty()))
    }

    async fn read_file_at(
        &self,
        _: StoragePath,
        writer: &mut (dyn AsyncWrite + Unpin),
        _: Range<u64>,
    ) -> Result<u64, ReadFileAtError> {
        let _reader = self.reader.borrow_mut().take();
        writer
            .write_all(&[1, 2, 3])
            .await
            .map_err(ReadFileAtError::Write)?;
        self.release.notified().await;
        Ok(3)
    }
}

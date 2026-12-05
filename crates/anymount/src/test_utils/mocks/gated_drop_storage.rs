use crate::domain::Storage;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::{Receiver, Sender},
};

pub struct GatedDropStorage {
    pub entered: Sender<()>,
    pub release: Receiver<()>,
    pub dropped: Arc<AtomicBool>,
}

#[async_trait::async_trait(?Send)]
impl Storage for GatedDropStorage {}

impl Drop for GatedDropStorage {
    fn drop(&mut self) {
        let _ = self.entered.send(());
        let _ = self.release.recv();
        self.dropped.store(true, Ordering::SeqCst);
    }
}

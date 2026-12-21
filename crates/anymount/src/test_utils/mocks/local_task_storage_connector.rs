use std::{cell::RefCell, rc::Rc};

use crate::domain::{ConnectStorageError, Storage, StorageConnector};

pub struct LocalTaskStorageConnector(Rc<RefCell<Option<Box<dyn Storage>>>>);

impl LocalTaskStorageConnector {
    pub fn new(storage: impl Storage + 'static) -> Self {
        Self(Rc::new(RefCell::new(Some(Box::new(storage)))))
    }
}

#[async_trait::async_trait(?Send)]
impl StorageConnector for LocalTaskStorageConnector {
    async fn connect(&self) -> Result<Box<dyn Storage>, ConnectStorageError> {
        let storage = self.0.clone();
        tokio::task::spawn_local(async move { storage.borrow_mut().take() })
            .await
            .expect("connect local storage")
            .ok_or(ConnectStorageError::Failed {
                kind: "local-test",
                message: "storage already connected".into(),
            })
    }
}

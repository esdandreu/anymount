use crate::domain::{ConnectStorageError, Storage, StorageConnector};
use std::{cell::RefCell, future::Future};

pub struct ConnectOnce<F>(RefCell<Option<F>>);

impl<F> ConnectOnce<F> {
    pub fn new(connect: F) -> Self {
        Self(RefCell::new(Some(connect)))
    }
}

#[async_trait::async_trait(?Send)]
impl<F, Fut> StorageConnector for ConnectOnce<F>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<Box<dyn Storage>, ConnectStorageError>>
        + 'static,
{
    async fn connect(&self) -> Result<Box<dyn Storage>, ConnectStorageError> {
        let connect = self.0.borrow_mut().take().expect("only connect once");
        connect().await
    }
}

use async_trait::async_trait;
use futures::channel::oneshot;

use crate::domain::{ConnectorObserver, StorageConnector};

#[derive(Debug)]
pub struct ObserveConnector<F>(F);

impl<F> ObserveConnector<F> {
    pub fn new(observe: F) -> Self {
        Self(observe)
    }
}

#[async_trait(?Send)]
impl<F, Fut> ConnectorObserver for ObserveConnector<F>
where
    F: FnOnce(oneshot::Receiver<()>) -> Fut,
    Fut: Future<Output = ()>,
{
    async fn observe(
        self: Box<Self>,
        _connector: &dyn StorageConnector,
        stopped: oneshot::Receiver<()>,
    ) {
        (self.0)(stopped).await;
    }
}

use async_trait::async_trait;
use std::path::Path;

use super::{ConnectMountError, DisconnectMountError, UnregisterMountError};

#[async_trait(?Send)]
pub trait Mount {
    fn name(&self) -> &str;

    fn root(&self) -> &Path;

    fn is_connected(&self) -> bool;

    async fn connect(&self) -> Result<(), ConnectMountError>;

    async fn disconnect(&self) -> Result<(), DisconnectMountError>;

    async fn unregister(&self) -> Result<(), UnregisterMountError>;
}

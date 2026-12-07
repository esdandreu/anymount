use crate::{app::MountConfig, mount_service::MountService};
use async_trait::async_trait;

pub struct MockMountService {
    pub mounts: Vec<MountConfig>,
    pub connected: Vec<String>,
    pub disconnected: Vec<String>,
    pub fail_disconnect: bool,
    pub fail_list: bool,
    pub fail_shutdown: bool,
}

impl MockMountService {
    pub fn new(mounts: impl IntoIterator<Item = MountConfig>) -> Self {
        Self {
            mounts: mounts.into_iter().collect(),
            connected: Vec::new(),
            disconnected: Vec::new(),
            fail_disconnect: false,
            fail_list: false,
            fail_shutdown: false,
        }
    }
}

#[async_trait(?Send)]
impl MountService for MockMountService {
    async fn list(&self) -> color_eyre::Result<Vec<MountConfig>> {
        if self.fail_list {
            return Err(color_eyre::eyre::eyre!("list failed"));
        }
        Ok(self.mounts.clone())
    }

    async fn connect(&mut self, name: &str) -> color_eyre::Result<()> {
        self.connected.push(name.to_owned());
        if let Some(mount) =
            self.mounts.iter_mut().find(|mount| mount.name == name)
        {
            mount.is_connected = true;
        }
        Ok(())
    }

    async fn disconnect(&mut self, name: &str) -> color_eyre::Result<()> {
        if self.fail_disconnect {
            return Err(color_eyre::eyre::eyre!("disconnect failed"));
        }
        self.disconnected.push(name.to_owned());
        if let Some(mount) =
            self.mounts.iter_mut().find(|mount| mount.name == name)
        {
            mount.is_connected = false;
        }
        Ok(())
    }

    fn retry_renewal(&self, _name: &str) -> bool {
        false
    }

    async fn shutdown(&mut self) -> color_eyre::Result<()> {
        if self.fail_shutdown {
            return Err(color_eyre::eyre::eyre!("shutdown failed"));
        }
        for mount in &mut self.mounts {
            if mount.is_connected {
                self.disconnected.push(mount.name.clone());
                mount.is_connected = false;
            }
        }
        Ok(())
    }
}

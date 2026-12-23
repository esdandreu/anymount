use crate::{app::MountConfig, mount_service::MountService};
use anymount::domain::RetryRenewalOutcome;
use async_trait::async_trait;

pub struct MockMountService {
    pub mounts: Vec<MountConfig>,
    pub connected: Vec<String>,
    pub disconnected: Vec<String>,
    pub fail_shutdown_once: bool,
    pub shutdown_attempts: usize,
    pub abandoned: Vec<String>,
    pub stopped: Vec<String>,
    pub retry_outcome: RetryRenewalOutcome,
}

impl MockMountService {
    pub fn new(mounts: impl IntoIterator<Item = MountConfig>) -> Self {
        Self {
            mounts: mounts.into_iter().collect(),
            connected: Vec::new(),
            disconnected: Vec::new(),
            fail_shutdown_once: false,
            shutdown_attempts: 0,
            abandoned: Vec::new(),
            stopped: Vec::new(),
            retry_outcome: RetryRenewalOutcome::NothingToRetry,
        }
    }
}

#[async_trait(?Send)]
impl MountService for MockMountService {
    async fn list(&self) -> color_eyre::Result<Vec<MountConfig>> {
        Ok(self.mounts.clone())
    }

    async fn connect(&mut self, name: &str) -> color_eyre::Result<()> {
        self.connected.push(name.to_owned());
        if let Some(mount) =
            self.mounts.iter_mut().find(|mount| mount.name == name)
        {
            mount.is_connected = true;
            mount.is_owned = true;
        }
        Ok(())
    }

    async fn disconnect(&mut self, name: &str) -> color_eyre::Result<()> {
        self.disconnected.push(name.to_owned());
        if let Some(mount) =
            self.mounts.iter_mut().find(|mount| mount.name == name)
        {
            mount.is_connected = false;
            mount.is_owned = false;
        }
        Ok(())
    }

    async fn abandon_save(&mut self, name: &str) -> color_eyre::Result<()> {
        self.abandoned.push(name.to_owned());
        if let Some(mount) =
            self.mounts.iter_mut().find(|mount| mount.name == name)
        {
            mount.save_pending = false;
            mount.is_owned = false;
        }
        Ok(())
    }

    async fn retry_renewal(&self, _name: &str) -> RetryRenewalOutcome {
        self.retry_outcome
    }

    async fn shutdown(&mut self) -> color_eyre::Result<()> {
        self.shutdown_attempts += 1;
        for mount in &mut self.mounts {
            if mount.is_owned {
                if mount.is_connected {
                    self.stopped.push(mount.name.clone());
                }
                mount.is_connected = false;
                if self.fail_shutdown_once && mount.name == "First" {
                    mount.save_pending = true;
                } else {
                    mount.is_owned = false;
                    mount.save_pending = false;
                }
            }
        }
        if std::mem::take(&mut self.fail_shutdown_once) {
            return Err(color_eyre::eyre::eyre!("credential save failed"));
        }
        Ok(())
    }
}

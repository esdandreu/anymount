use crate::{app::MountConfig, mount_service::MountService};
use async_trait::async_trait;

pub struct MockMountService {
    pub mounts: Vec<MountConfig>,
    pub connected: Vec<String>,
    pub disconnected: Vec<String>,
}

impl MockMountService {
    pub fn new(mounts: impl IntoIterator<Item = MountConfig>) -> Self {
        Self {
            mounts: mounts.into_iter().collect(),
            connected: Vec::new(),
            disconnected: Vec::new(),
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
        }
        Ok(())
    }

    async fn disconnect(&mut self, name: &str) -> color_eyre::Result<()> {
        self.disconnected.push(name.to_owned());
        if let Some(mount) =
            self.mounts.iter_mut().find(|mount| mount.name == name)
        {
            mount.is_connected = false;
        }
        Ok(())
    }

    async fn shutdown(&mut self) -> color_eyre::Result<()> {
        Ok(())
    }
}

#[derive(Clone, Default)]
pub struct MountState {
    pub ready: std::rc::Rc<std::cell::Cell<bool>>,
    pub fail: std::rc::Rc<std::cell::Cell<bool>>,
    pub disconnects: std::rc::Rc<std::cell::Cell<usize>>,
    pub drops: std::rc::Rc<std::cell::Cell<usize>>,
    pub connected: std::rc::Rc<std::cell::Cell<bool>>,
}

pub struct GatedMount(pub MountState);

impl Drop for GatedMount {
    fn drop(&mut self) {
        self.0.drops.set(self.0.drops.get() + 1);
    }
}

#[async_trait(?Send)]
impl anymount::domain::Mount for GatedMount {
    fn name(&self) -> &str {
        "workspace"
    }

    fn root(&self) -> &std::path::Path {
        std::path::Path::new("/workspace")
    }

    fn is_connected(&self) -> bool {
        self.0.connected.get()
    }

    async fn connect(&self) -> Result<(), anymount::domain::ConnectMountError> {
        self.0.connected.set(true);
        Ok(())
    }

    async fn disconnect(
        &self,
    ) -> Result<(), anymount::domain::DisconnectMountError> {
        self.0.disconnects.set(self.0.disconnects.get() + 1);
        std::future::poll_fn(|_| {
            if self.0.ready.get() {
                std::task::Poll::Ready(())
            } else {
                std::task::Poll::Pending
            }
        })
        .await;
        if self.0.fail.get() {
            return Err(anymount::domain::DisconnectMountError {
                path: self.root().to_owned(),
                message: "gated failure".to_owned(),
            });
        }
        self.0.connected.set(false);
        Ok(())
    }

    async fn unregister(
        &self,
    ) -> Result<(), anymount::domain::UnregisterMountError> {
        Ok(())
    }
}

pub struct Configs;

impl anymount::ConfigRepository for Configs {
    type Iter<'a> = std::iter::Once<anymount::Config>;

    fn list(&self) -> Self::Iter<'_> {
        std::iter::once(anymount::Config {
            mount: anymount::domain::MountConfig {
                name: "workspace".to_owned(),
                path: "/workspace".into(),
                storage: Box::new(anymount::storages::OneDriveConfig {
                    root: "/".into(),
                    endpoint: String::new(),
                    access_token: None,
                    refresh_token: None,
                    client_id: None,
                    token_expiry_buffer_secs: None,
                }),
            },
            driver: None,
        })
    }
}

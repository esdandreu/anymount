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

#[async_trait::async_trait(?Send)]
impl anymount::ConfigRepository for Configs {
    fn list(&self) -> Box<dyn Iterator<Item = anymount::ConfigMetadata> + '_> {
        Box::new(std::iter::once(
            config("workspace", "/workspace".into()).into(),
        ))
    }

    fn find(
        &self,
        name: &str,
    ) -> Result<anymount::LoadedConfig, anymount::domain::ConfigLookupError>
    {
        if name != "workspace" {
            return Err(anymount::domain::ConfigLookupError::NotFound {
                name: name.to_owned(),
            });
        }
        anymount::LoadedConfig::new(
            config(name, "/workspace".into()),
            name.to_owned(),
        )
        .map_err(|_| anymount::domain::ConfigLookupError::Invalid)
    }

    async fn save_credentials(
        &self,
        _: &anymount::domain::ConfigRecordId,
        _: u64,
    ) -> Result<Option<u64>, anymount::domain::SaveCredentialsError> {
        Err(anymount::domain::SaveCredentialsError)
    }
}

#[derive(Clone, Default)]
pub struct MutableConfigs(
    pub std::sync::Arc<std::sync::Mutex<Vec<(String, std::path::PathBuf)>>>,
    pub std::sync::Arc<std::sync::Mutex<Option<std::path::PathBuf>>>,
);

#[async_trait::async_trait(?Send)]
impl anymount::ConfigRepository for MutableConfigs {
    fn list(&self) -> Box<dyn Iterator<Item = anymount::ConfigMetadata> + '_> {
        Box::new(
            self.0
                .lock()
                .unwrap()
                .iter()
                .map(|(name, path)| config(name, path.clone()).into())
                .collect::<Vec<_>>()
                .into_iter(),
        )
    }

    fn find(
        &self,
        name: &str,
    ) -> Result<anymount::LoadedConfig, anymount::domain::ConfigLookupError>
    {
        let mut matches = self.list().filter(|record| record.name == name);
        let record = matches.next();
        if matches.next().is_some() {
            return Err(anymount::domain::ConfigLookupError::NotFound {
                name: name.to_owned(),
            });
        }
        let record = record.ok_or_else(|| {
            anymount::domain::ConfigLookupError::NotFound {
                name: name.to_owned(),
            }
        })?;
        *self.1.lock().unwrap() = Some(record.path.clone());
        anymount::LoadedConfig::new(
            config(&record.name, record.path),
            name.to_owned(),
        )
        .map_err(|_| anymount::domain::ConfigLookupError::Invalid)
    }

    async fn save_credentials(
        &self,
        _: &anymount::domain::ConfigRecordId,
        _: u64,
    ) -> Result<Option<u64>, anymount::domain::SaveCredentialsError> {
        Err(anymount::domain::SaveCredentialsError)
    }
}

fn config(name: &str, path: std::path::PathBuf) -> anymount::Config {
    anymount::Config {
        mount: anymount::domain::MountConfig {
            name: name.to_owned(),
            path,
            storage: Box::new(anymount::storages::OneDriveConfig {
                root: "/".into(),
                endpoint: "https://graph.microsoft.com/v1.0".to_owned(),
                access_token: None,
                refresh_token: None,
                client_id: None,
                token_expiry_buffer_secs: None,
                expires_at: None,
                scopes: None,
                binding: None,
                credential_generation: 0,
            }),
        },
        driver: None,
    }
}

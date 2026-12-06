use std::collections::HashMap;
use std::sync::Arc;

use crate::app::MountConfig;
use anymount::ConfigRepository;
use anymount::connected_mount::ConnectedMount;
use async_trait::async_trait;

#[async_trait(?Send)]
pub trait MountService {
    async fn list(&self) -> color_eyre::Result<Vec<MountConfig>>;
    async fn connect(&mut self, name: &str) -> color_eyre::Result<()>;
    async fn disconnect(&mut self, name: &str) -> color_eyre::Result<()>;
    async fn shutdown(&mut self) -> color_eyre::Result<()>;
}

pub struct AnymountMountService {
    repository: Arc<dyn ConfigRepository>,
    active_mounts: HashMap<String, OwnedMount>,
}

struct OwnedMount {
    mount: OwnedConnection,
    config: MountConfig,
}

enum OwnedConnection {
    Connected(ConnectedMount),
    #[cfg(test)]
    Fake(Box<dyn anymount::domain::Mount>),
}

impl OwnedConnection {
    fn is_connected(&self) -> bool {
        match self {
            Self::Connected(mount) => mount.is_connected(),
            #[cfg(test)]
            Self::Fake(mount) => mount.is_connected(),
        }
    }

    async fn disconnect(&mut self) -> color_eyre::Result<()> {
        match self {
            Self::Connected(mount) => mount.disconnect().await?,
            #[cfg(test)]
            Self::Fake(mount) => mount.disconnect().await?,
        }
        Ok(())
    }
}

impl AnymountMountService {
    pub fn new(repository: impl ConfigRepository + 'static) -> Self {
        Self {
            repository: Arc::new(repository),
            active_mounts: HashMap::new(),
        }
    }
}

#[async_trait(?Send)]
impl MountService for AnymountMountService {
    async fn list(&self) -> color_eyre::Result<Vec<MountConfig>> {
        let mut mounts = Vec::new();
        for record in self.repository.list() {
            let config = &record;
            if let Some(owned) = self.active_mounts.get(&config.name) {
                if !mounts
                    .iter()
                    .any(|row: &MountConfig| row.name == config.name)
                {
                    let mut row = owned.config.clone();
                    row.is_connected = owned.mount.is_connected();
                    mounts.push(row);
                }
            } else {
                mounts.push(MountConfig {
                    name: config.name.clone(),
                    path: config.path.clone(),
                    storage_type: config.storage_type.clone(),
                    is_connected: false,
                });
            }
        }
        for (name, owned) in &self.active_mounts {
            if !mounts.iter().any(|row| &row.name == name) {
                let mut row = owned.config.clone();
                row.is_connected = owned.mount.is_connected();
                mounts.push(row);
            }
        }
        mounts.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(mounts)
    }

    async fn connect(&mut self, name: &str) -> color_eyre::Result<()> {
        if self.active_mounts.contains_key(name) {
            return Err(color_eyre::eyre::eyre!(
                "mount '{name}' is already owned by this TUI session"
            ));
        }
        let record = self.repository.find(name)?;
        let mount =
            ConnectedMount::connect(&record, Arc::clone(&self.repository))
                .await?;
        let config = record.metadata();
        let config = MountConfig {
            name: config.name,
            path: config.path,
            storage_type: config.storage_type,
            is_connected: true,
        };
        self.active_mounts.insert(
            name.to_owned(),
            OwnedMount {
                mount: OwnedConnection::Connected(mount),
                config,
            },
        );
        Ok(())
    }

    async fn disconnect(&mut self, name: &str) -> color_eyre::Result<()> {
        let mount = self.active_mounts.get_mut(name).ok_or_else(|| {
            color_eyre::eyre::eyre!(
                "mount '{name}' was not connected by this TUI session"
            )
        })?;
        mount.mount.disconnect().await?;
        self.active_mounts.remove(name);
        Ok(())
    }

    async fn shutdown(&mut self) -> color_eyre::Result<()> {
        let mut errors = Vec::new();
        let names: Vec<_> = self.active_mounts.keys().cloned().collect();
        for name in names {
            if let Err(error) = self.disconnect(&name).await {
                errors.push(format!("{name}: {error}"));
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(color_eyre::eyre::eyre!(
                "failed to clean up mounts: {}",
                errors.join("; ")
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        future::Future,
        task::{Context, Poll, Waker},
    };

    use crate::{
        app::App,
        event::AppEvent,
        test_utils::{GatedMount, MockConfigRepository, MountState},
    };
    use ratatui::{Terminal, backend::TestBackend};

    use super::{
        AnymountMountService, MountService, OwnedConnection, OwnedMount,
    };

    fn owned(state: &MountState, name: &str) -> OwnedMount {
        OwnedMount {
            mount: OwnedConnection::Fake(Box::new(GatedMount(state.clone()))),
            config: crate::app::MountConfig {
                name: name.to_owned(),
                path: "/workspace".into(),
                storage_type: "original".to_owned(),
                is_connected: true,
            },
        }
    }

    fn workspace_repository() -> MockConfigRepository {
        MockConfigRepository::new(vec![(
            "workspace".into(),
            "/workspace".into(),
        )])
    }

    #[tokio::test]
    async fn lists_an_empty_repository() {
        let service =
            AnymountMountService::new(MockConfigRepository::default());

        assert!(
            service
                .list()
                .await
                .expect("list should succeed")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn refreshes_configuration_records_for_each_operation() {
        let repository = MockConfigRepository::default();
        let mut service = AnymountMountService::new(repository.clone());
        service.list().await.expect("first list");
        service.list().await.expect("second list");
        assert!(service.connect("missing").await.is_err());
        assert_eq!(repository.reads(), 3);
    }

    #[tokio::test]
    async fn listing_reflects_repository_changes() {
        let repository = MockConfigRepository::default();
        repository
            .0
            .lock()
            .unwrap()
            .push(("first".into(), "/first".into()));
        let service = AnymountMountService::new(repository.clone());

        assert_eq!(
            service.list().await.expect("list")[0].path,
            std::path::Path::new("/first")
        );
        *repository.0.lock().unwrap() = vec![
            ("first".into(), "/updated".into()),
            ("second".into(), "/second".into()),
        ];
        let mounts = service.list().await.expect("refreshed list");
        assert_eq!(mounts[0].path, std::path::Path::new("/updated"));
        assert_eq!(mounts[1].name, "second");
        repository.0.lock().unwrap().clear();
        assert!(service.list().await.expect("empty list").is_empty());
    }

    #[tokio::test]
    async fn connecting_a_removed_configuration_fails() {
        let repository = MockConfigRepository::default();
        repository
            .0
            .lock()
            .unwrap()
            .push(("first".into(), "/first".into()));
        let mut service = AnymountMountService::new(repository.clone());
        repository.0.lock().unwrap().clear();

        let error = service.connect("first").await.expect_err("removed config");
        assert_eq!(
            error.to_string(),
            "configuration 'first' was not found or is ambiguous"
        );
    }

    #[tokio::test]
    async fn connecting_uses_the_latest_configuration() {
        let repository = MockConfigRepository::default();
        repository
            .0
            .lock()
            .unwrap()
            .push(("first".into(), "/old".into()));
        let mut service = AnymountMountService::new(repository.clone());
        repository.0.lock().unwrap()[0].1 = "/new".into();

        assert!(service.connect("first").await.is_err());
        assert_eq!(
            repository.1.lock().unwrap().as_deref(),
            Some(std::path::Path::new("/new"))
        );
    }

    #[tokio::test]
    async fn cannot_disconnect_mount_not_connected_by_session() {
        let mut service =
            AnymountMountService::new(MockConfigRepository::default());

        let error = service
            .disconnect("missing")
            .await
            .expect_err("disconnect should fail");

        assert_eq!(
            error.to_string(),
            "mount 'missing' was not connected by this TUI session"
        );
    }

    #[tokio::test]
    async fn regression_listing_and_duplicate_connect_preserve_the_owned_mount()
    {
        let state = MountState::default();
        let repository = MockConfigRepository::default();
        repository
            .0
            .lock()
            .unwrap()
            .push(("workspace".into(), "/workspace".into()));
        let mut service = AnymountMountService::new(repository.clone());
        assert!(!service.list().await.expect("list")[0].is_connected);
        state.connected.set(true);
        service
            .active_mounts
            .insert("workspace".to_owned(), owned(&state, "workspace"));
        repository.0.lock().unwrap()[0].1 = "/changed".into();
        let listed = service.list().await.expect("list");
        assert!(listed[0].is_connected);
        assert_eq!(listed[0].path, std::path::Path::new("/workspace"));
        assert_eq!(listed[0].storage_type, "original");
        repository
            .0
            .lock()
            .unwrap()
            .push(("workspace".into(), "/duplicate".into()));
        let listed = service.list().await.expect("ambiguous list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].path, std::path::Path::new("/workspace"));
        assert_eq!(listed[0].storage_type, "original");
        assert!(service.connect("workspace").await.is_err());
        assert_eq!(state.drops.get(), 0);
        state.connected.set(false);
        assert!(!service.list().await.expect("list")[0].is_connected);
        assert!(service.connect("workspace").await.is_err());
        repository.0.lock().unwrap().clear();
        let listed = service.list().await.expect("removed list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].path, std::path::Path::new("/workspace"));
        assert_eq!(listed[0].storage_type, "original");
        assert!(service.connect("workspace").await.is_err());
        assert!(repository.1.lock().unwrap().is_none());
        assert_eq!(state.drops.get(), 0);
    }

    #[tokio::test]
    async fn failed_disconnect_keeps_owner_for_retry() {
        let state = MountState::default();
        state.ready.set(true);
        state.fail.set(true);
        state.connected.set(true);
        let repository = MockConfigRepository::default();
        repository
            .0
            .lock()
            .unwrap()
            .push(("workspace".into(), "/updated".into()));
        let mut service = AnymountMountService::new(repository.clone());
        service
            .active_mounts
            .insert("workspace".to_owned(), owned(&state, "workspace"));
        assert!(service.disconnect("workspace").await.is_err());
        let listed = service.list().await.expect("owned mount after failure");
        assert!(listed[0].is_connected);
        assert_eq!(listed[0].path, std::path::Path::new("/workspace"));
        assert_eq!(listed[0].storage_type, "original");
        assert_eq!(state.drops.get(), 0);
        state.fail.set(false);
        service.disconnect("workspace").await.expect("retry");
        assert_eq!(state.disconnects.get(), 2);
        assert_eq!(state.drops.get(), 1);
        let listed = service.list().await.expect("latest configuration");
        assert!(!listed[0].is_connected);
        assert_eq!(listed[0].path, std::path::Path::new("/updated"));
        assert_ne!(listed[0].storage_type, "original");
        assert!(service.connect("workspace").await.is_err());
        assert_eq!(
            repository.1.lock().unwrap().as_deref(),
            Some(std::path::Path::new("/updated"))
        );
    }

    #[tokio::test]
    async fn regression_normal_exit_waits_for_owned_mount() {
        let state = MountState::default();
        let mut service = AnymountMountService::new(workspace_repository());
        service
            .active_mounts
            .insert("workspace".to_owned(), owned(&state, "workspace"));
        let mut app = App::new(service).await.expect("app");
        let sender = app.events.sender();
        app.running = false;
        let terminal =
            Terminal::new(TestBackend::new(80, 20)).expect("terminal");
        let mut run = std::pin::pin!(app.run(terminal));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(matches!(run.as_mut().poll(&mut cx), Poll::Pending));
        assert!(sender.send(crate::event::Event::Tick).is_err());
        assert_eq!(state.drops.get(), 0);
        state.ready.set(true);
        assert!(matches!(run.as_mut().poll(&mut cx), Poll::Ready(Ok(()))));
        assert_eq!(state.disconnects.get(), 1);
        assert_eq!(state.drops.get(), 1);
    }

    #[tokio::test]
    async fn regression_exit_retries_failed_owner_and_waits_for_all_owners() {
        let first = MountState::default();
        let second = MountState::default();
        first.fail.set(true);
        first.ready.set(true);
        let mut service = AnymountMountService::new(workspace_repository());
        service
            .active_mounts
            .insert("workspace".to_owned(), owned(&first, "workspace"));
        service
            .active_mounts
            .insert("other".to_owned(), owned(&second, "other"));
        let mut app = App::new(service).await.expect("app");
        let sender = app.events.sender();
        app.mounts_list.select(Some(
            app.mounts
                .iter()
                .position(|row| row.name == "workspace")
                .unwrap(),
        ));
        app.events.send(AppEvent::Disconnect);
        app.events.send(AppEvent::Quit);
        let terminal =
            Terminal::new(TestBackend::new(80, 20)).expect("terminal");
        let mut run = std::pin::pin!(app.run(terminal));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(matches!(run.as_mut().poll(&mut cx), Poll::Pending));
        assert!(sender.send(crate::event::Event::Tick).is_err());
        assert_eq!(first.drops.get() + second.drops.get(), 0);
        first.ready.set(true);
        second.ready.set(true);
        let result = match run.as_mut().poll(&mut cx) {
            Poll::Ready(result) => result,
            Poll::Pending => panic!("cleanup should complete"),
        };
        let error = result.expect_err("cleanup should fail").to_string();
        assert!(error.contains("gated failure"));
        assert_eq!(first.disconnects.get(), 2);
        assert_eq!(second.disconnects.get(), 1);
    }
}

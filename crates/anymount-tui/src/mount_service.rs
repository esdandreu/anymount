use std::collections::HashMap;

use crate::app::MountConfig;
use anymount::{ConfigRepository, domain::Mount, mount};
use async_trait::async_trait;

#[async_trait(?Send)]
pub trait MountService {
    async fn list(&self) -> color_eyre::Result<Vec<MountConfig>>;
    async fn connect(&mut self, name: &str) -> color_eyre::Result<()>;
    async fn disconnect(&mut self, name: &str) -> color_eyre::Result<()>;
    async fn shutdown(&mut self) -> color_eyre::Result<()>;
}

pub struct AnymountMountService<R> {
    repository: R,
    active_mounts: HashMap<String, Box<dyn Mount>>,
}

impl<R> AnymountMountService<R> {
    pub fn new(repository: R) -> Self {
        Self {
            repository,
            active_mounts: HashMap::new(),
        }
    }
}

#[async_trait(?Send)]
impl<R> MountService for AnymountMountService<R>
where
    R: ConfigRepository,
{
    async fn list(&self) -> color_eyre::Result<Vec<MountConfig>> {
        Ok(self
            .repository
            .list()
            .map(|config| MountConfig {
                is_connected: self
                    .active_mounts
                    .get(&config.mount.name)
                    .is_some_and(|mount| mount.is_connected()),
                name: config.mount.name,
                path: config.mount.path,
                storage_type: config.mount.storage.kind().to_owned(),
            })
            .collect())
    }

    async fn connect(&mut self, name: &str) -> color_eyre::Result<()> {
        if self.active_mounts.contains_key(name) {
            return Err(color_eyre::eyre::eyre!(
                "mount '{name}' is already owned by this TUI session"
            ));
        }
        let config = self.repository.find(name)?;
        let mount = mount(config).await?;
        self.active_mounts.insert(name.to_owned(), mount);
        Ok(())
    }

    async fn disconnect(&mut self, name: &str) -> color_eyre::Result<()> {
        let mount = self.active_mounts.get(name).ok_or_else(|| {
            color_eyre::eyre::eyre!(
                "mount '{name}' was not connected by this TUI session"
            )
        })?;
        mount.disconnect().await?;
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
    use anymount::{Config, ConfigRepository, domain::MountConfig};
    use std::{
        future::Future,
        task::{Context, Poll, Waker},
    };

    use crate::{
        app::App,
        event::AppEvent,
        test_utils::{MockConfigRepository, MockMount},
    };
    use ratatui::{Terminal, backend::TestBackend};

    use super::{AnymountMountService, MountService};

    fn workspace_repository() -> impl ConfigRepository {
        MockConfigRepository(|| {
            [Config {
                mount: MountConfig {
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
            }]
        })
    }

    #[tokio::test]
    async fn lists_an_empty_repository() {
        let service =
            AnymountMountService::new(MockConfigRepository(std::iter::empty));

        assert!(
            service
                .list()
                .await
                .expect("list should succeed")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn cannot_disconnect_mount_not_connected_by_session() {
        let mut service =
            AnymountMountService::new(MockConfigRepository(std::iter::empty));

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
        let (mount, state) = MockMount::new("workspace", "/workspace");
        let mut service = AnymountMountService::new(workspace_repository());
        assert!(!service.list().await.expect("list")[0].is_connected);
        state.connected.set(true);
        service
            .active_mounts
            .insert("workspace".to_owned(), Box::new(mount));
        assert!(service.list().await.expect("list")[0].is_connected);
        assert!(service.connect("workspace").await.is_err());
        assert_eq!(state.drops.get(), 0);
        state.connected.set(false);
        assert!(!service.list().await.expect("list")[0].is_connected);
        assert!(service.connect("workspace").await.is_err());
        assert_eq!(state.drops.get(), 0);
    }

    #[tokio::test]
    async fn failed_disconnect_keeps_owner_for_retry() {
        let (mount, state) = MockMount::new("workspace", "/workspace");
        state.allow_disconnect();
        state.failure.set(Some("gated failure"));
        let mut service = AnymountMountService::new(workspace_repository());
        service
            .active_mounts
            .insert("workspace".to_owned(), Box::new(mount));
        assert!(service.disconnect("workspace").await.is_err());
        assert_eq!(state.drops.get(), 0);
        state.failure.set(None);
        service.disconnect("workspace").await.expect("retry");
        assert_eq!(state.disconnects.get(), 2);
        assert_eq!(state.drops.get(), 1);
    }

    #[tokio::test]
    async fn regression_normal_exit_waits_for_owned_mount() {
        let (mount, state) = MockMount::new("workspace", "/workspace");
        let mut service = AnymountMountService::new(workspace_repository());
        service
            .active_mounts
            .insert("workspace".to_owned(), Box::new(mount));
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
        state.allow_disconnect();
        assert!(matches!(run.as_mut().poll(&mut cx), Poll::Ready(Ok(()))));
        assert_eq!(state.disconnects.get(), 1);
        assert_eq!(state.drops.get(), 1);
    }

    #[tokio::test]
    async fn regression_exit_waits_for_all_owners_and_reports_loop_and_cleanup_errors()
     {
        let (workspace, first) = MockMount::new("workspace", "/workspace");
        let (other, second) = MockMount::new("other", "/other");
        first.failure.set(Some("gated failure"));
        first.allow_disconnect();
        let mut service = AnymountMountService::new(workspace_repository());
        service
            .active_mounts
            .insert("workspace".to_owned(), Box::new(workspace));
        service
            .active_mounts
            .insert("other".to_owned(), Box::new(other));
        let mut app = App::new(service).await.expect("app");
        let sender = app.events.sender();
        app.mounts_list.select_next(app.mounts.len());
        app.events.send(AppEvent::Disconnect);
        let terminal =
            Terminal::new(TestBackend::new(80, 20)).expect("terminal");
        let mut run = std::pin::pin!(app.run(terminal));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(matches!(run.as_mut().poll(&mut cx), Poll::Pending));
        assert!(sender.send(crate::event::Event::Tick).is_err());
        assert_eq!(first.drops.get() + second.drops.get(), 0);
        second.allow_disconnect();
        let result = match run.as_mut().poll(&mut cx) {
            Poll::Ready(result) => result,
            Poll::Pending => panic!("cleanup should complete"),
        };
        let error = result
            .expect_err("loop and cleanup should fail")
            .to_string();
        assert!(error.contains("cleanup also failed"));
        assert!(error.contains("gated failure"));
        assert_eq!(first.disconnects.get(), 2);
        assert_eq!(second.disconnects.get(), 1);
    }
}

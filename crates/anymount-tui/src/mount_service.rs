use std::collections::HashMap;

use crate::app::MountConfig;
use anymount::{Config, ConfigRepository, domain::Mount, mount};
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
    active_mounts: HashMap<String, OwnedMount>,
}

struct OwnedMount {
    mount: Box<dyn Mount>,
    config: MountConfig,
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
impl<R: ConfigRepository<Config = Config>> MountService
    for AnymountMountService<R>
{
    async fn list(&self) -> color_eyre::Result<Vec<MountConfig>> {
        let mut mounts = Vec::new();
        for config in self.repository.list().map(|config| config.mount) {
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
                    name: config.name,
                    path: config.path,
                    storage_type: config.storage.kind().to_owned(),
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
        let config = self.repository.find(name)?;
        let mount = mount(&config).await?;
        let config = config.mount;
        let config = MountConfig {
            name: config.name,
            path: config.path,
            storage_type: config.storage.kind().to_owned(),
            is_connected: true,
        };
        self.active_mounts
            .insert(name.to_owned(), OwnedMount { mount, config });
        Ok(())
    }

    async fn disconnect(&mut self, name: &str) -> color_eyre::Result<()> {
        let mount = self.active_mounts.get(name).ok_or_else(|| {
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
        cell::RefCell,
        future::Future,
        rc::Rc,
        task::{Context, Poll, Waker},
    };

    use crate::{app::App, event::AppEvent, test_utils::MockMount};
    use anymount::{
        Config, ConfigLookupError, ConfigRepository, MountError,
        config::MountConfig, domain::Mount, storages::OneDriveConfig,
    };
    use anymount_test::MockConfigRepository;
    use ratatui::{Terminal, backend::TestBackend};

    use super::{AnymountMountService, MountService, OwnedMount};

    fn owned(mount: MockMount) -> OwnedMount {
        let config = crate::app::MountConfig {
            name: mount.name().to_owned(),
            path: mount.root().to_path_buf(),
            storage_type: "original".to_owned(),
            is_connected: true,
        };
        OwnedMount {
            mount: Box::new(mount),
            config,
        }
    }

    fn config(name: &str, path: &str) -> Config {
        Config {
            mount: MountConfig {
                name: name.to_owned(),
                path: path.into(),
                storage: Box::new(OneDriveConfig {
                    root: "/".into(),
                    endpoint: String::new(),
                    access_token: None,
                    refresh_token: None,
                    client_id: None,
                    token_expiry_buffer_secs: None,
                }),
            },
            driver: None,
        }
    }

    fn workspace_repository() -> impl ConfigRepository<Config = Config> {
        MockConfigRepository(|| [config("workspace", "/workspace")])
    }

    #[derive(Default)]
    struct TestCatalog {
        entries: RefCell<Vec<(&'static str, &'static str)>>,
    }

    impl TestCatalog {
        fn repository(
            self: Rc<Self>,
        ) -> impl ConfigRepository<Config = Config> {
            MockConfigRepository(move || {
                self.entries
                    .borrow()
                    .iter()
                    .map(|&(name, path)| config(name, path))
                    .collect::<Vec<_>>()
            })
        }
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
    async fn listing_reflects_repository_changes() {
        let catalog = Rc::new(TestCatalog::default());
        catalog.entries.borrow_mut().push(("first", "/first"));
        let service = AnymountMountService::new(catalog.clone().repository());

        assert_eq!(
            service.list().await.expect("list")[0].path,
            std::path::Path::new("/first")
        );
        *catalog.entries.borrow_mut() =
            vec![("first", "/updated"), ("second", "/second")];
        let mounts = service.list().await.expect("refreshed list");
        assert_eq!(mounts[0].path, std::path::Path::new("/updated"));
        assert_eq!(mounts[1].name, "second");
        catalog.entries.borrow_mut().clear();
        assert!(service.list().await.expect("empty list").is_empty());
    }

    #[tokio::test]
    async fn connecting_a_removed_configuration_fails() {
        let catalog = Rc::new(TestCatalog::default());
        catalog.entries.borrow_mut().push(("first", "/first"));
        let mut service =
            AnymountMountService::new(catalog.clone().repository());
        catalog.entries.borrow_mut().clear();

        let error = service.connect("first").await.expect_err("removed config");
        assert_eq!(
            error.to_string(),
            "configuration 'first' was not found or is ambiguous"
        );
    }

    #[tokio::test]
    async fn connecting_uses_the_latest_configuration() {
        let catalog = Rc::new(TestCatalog::default());
        *catalog.entries.borrow_mut() =
            vec![("first", "/old"), ("first", "/duplicate")];
        let mut service =
            AnymountMountService::new(catalog.clone().repository());
        let error = service
            .connect("first")
            .await
            .expect_err("ambiguous config");
        assert!(error.downcast_ref::<ConfigLookupError>().is_some());

        *catalog.entries.borrow_mut() = vec![("first", "/new")];
        let error = service
            .connect("first")
            .await
            .expect_err("storage is not configured");
        assert!(error.downcast_ref::<MountError>().is_some());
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
        let catalog = Rc::new(TestCatalog::default());
        catalog
            .entries
            .borrow_mut()
            .push(("workspace", "/workspace"));
        let mut service =
            AnymountMountService::new(catalog.clone().repository());
        assert!(!service.list().await.expect("list")[0].is_connected);
        state.connected.set(true);
        service
            .active_mounts
            .insert("workspace".to_owned(), owned(mount));
        catalog.entries.borrow_mut()[0].1 = "/changed";
        let listed = service.list().await.expect("list");
        assert!(listed[0].is_connected);
        assert_eq!(listed[0].path, std::path::Path::new("/workspace"));
        assert_eq!(listed[0].storage_type, "original");
        catalog
            .entries
            .borrow_mut()
            .push(("workspace", "/duplicate"));
        let listed = service.list().await.expect("ambiguous list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].path, std::path::Path::new("/workspace"));
        assert_eq!(listed[0].storage_type, "original");
        let error =
            service.connect("workspace").await.expect_err("owned mount");
        assert_eq!(
            error.to_string(),
            "mount 'workspace' is already owned by this TUI session"
        );
        assert_eq!(state.drops.get(), 0);
        state.connected.set(false);
        assert!(!service.list().await.expect("list")[0].is_connected);
        assert!(service.connect("workspace").await.is_err());
        catalog.entries.borrow_mut().clear();
        let listed = service.list().await.expect("removed list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].path, std::path::Path::new("/workspace"));
        assert_eq!(listed[0].storage_type, "original");
        let error =
            service.connect("workspace").await.expect_err("owned mount");
        assert_eq!(
            error.to_string(),
            "mount 'workspace' is already owned by this TUI session"
        );
        assert_eq!(state.drops.get(), 0);
    }

    #[tokio::test]
    async fn failed_disconnect_keeps_owner_for_retry() {
        let (mount, state) = MockMount::new("workspace", "/workspace");
        state.allow_disconnect();
        state.failure.set(Some("gated failure"));
        state.connected.set(true);
        let catalog = Rc::new(TestCatalog::default());
        catalog.entries.borrow_mut().push(("workspace", "/updated"));
        let mut service = AnymountMountService::new(catalog.repository());
        service
            .active_mounts
            .insert("workspace".to_owned(), owned(mount));
        assert!(service.disconnect("workspace").await.is_err());
        let listed = service.list().await.expect("owned mount after failure");
        assert!(listed[0].is_connected);
        assert_eq!(listed[0].path, std::path::Path::new("/workspace"));
        assert_eq!(listed[0].storage_type, "original");
        assert_eq!(state.drops.get(), 0);
        state.failure.set(None);
        service.disconnect("workspace").await.expect("retry");
        assert_eq!(state.disconnects.get(), 2);
        assert_eq!(state.drops.get(), 1);
        let listed = service.list().await.expect("latest configuration");
        assert!(!listed[0].is_connected);
        assert_eq!(listed[0].path, std::path::Path::new("/updated"));
        assert_ne!(listed[0].storage_type, "original");
        let error = service
            .connect("workspace")
            .await
            .expect_err("storage is not configured");
        assert!(error.downcast_ref::<MountError>().is_some());
    }

    #[tokio::test]
    async fn regression_normal_exit_waits_for_owned_mount() {
        let (mount, state) = MockMount::new("workspace", "/workspace");
        let mut service = AnymountMountService::new(workspace_repository());
        service
            .active_mounts
            .insert("workspace".to_owned(), owned(mount));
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
            .insert("workspace".to_owned(), owned(workspace));
        service
            .active_mounts
            .insert("other".to_owned(), owned(other));
        let mut app = App::new(service).await.expect("app");
        let sender = app.events.sender();
        app.mounts_list.select(Some(
            app.mounts
                .iter()
                .position(|row| row.name == "workspace")
                .unwrap(),
        ));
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

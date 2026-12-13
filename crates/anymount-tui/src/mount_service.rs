use std::collections::HashMap;
use std::sync::Arc;

use crate::app::MountConfig;
use anymount::connected_mount::ConnectedMount;
use anymount::domain::AuthorizationError;
use anymount::{ConfigRepository, LoadedConfig, loaded_config::ConfigRecordId};
use async_trait::async_trait;

#[async_trait(?Send)]
pub trait MountService {
    async fn list(&self) -> color_eyre::Result<Vec<MountConfig>>;
    async fn connect(&mut self, name: &str) -> color_eyre::Result<()>;
    async fn disconnect(&mut self, name: &str) -> color_eyre::Result<()>;
    fn retry_renewal(&self, name: &str) -> bool;
    async fn shutdown(&mut self) -> color_eyre::Result<()>;
}

pub struct AnymountMountService {
    repository: Arc<
        dyn ConfigRepository<Record = LoadedConfig, RecordId = ConfigRecordId>
            + Send
            + Sync,
    >,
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

    fn sign_in_required(&self) -> bool {
        match self {
            Self::Connected(mount) => {
                mount.authorization_error()
                    == Some(AuthorizationError::SignInRequired)
            }
            #[cfg(test)]
            Self::Fake(_) => false,
        }
    }

    fn retry_renewal(&self) -> bool {
        match self {
            Self::Connected(mount) => mount.retry_renewal(),
            #[cfg(test)]
            Self::Fake(_) => false,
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
    pub fn new(
        repository: impl ConfigRepository<
            Record = LoadedConfig,
            RecordId = ConfigRecordId,
        > + Send
        + Sync
        + 'static,
    ) -> Self {
        Self {
            repository: Arc::new(repository),
            active_mounts: HashMap::new(),
        }
    }
}

#[async_trait(?Send)]
impl MountService for AnymountMountService {
    async fn list(&self) -> color_eyre::Result<Vec<MountConfig>> {
        let mut mounts: Vec<_> = self
            .repository
            .list()
            .filter(|config| !self.active_mounts.contains_key(&config.name))
            .map(|config| MountConfig {
                name: config.name,
                path: config.path,
                storage_type: config.storage_type,
                is_connected: false,
                sign_in_required: false,
            })
            .collect();
        mounts.extend(self.active_mounts.values().map(|owned| {
            let mut row = owned.config.clone();
            row.is_connected = owned.mount.is_connected();
            row.sign_in_required = owned.mount.sign_in_required();
            row
        }));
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
            sign_in_required: false,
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

    fn retry_renewal(&self, name: &str) -> bool {
        self.active_mounts
            .get(name)
            .is_some_and(|owned| owned.mount.retry_renewal())
    }

    async fn shutdown(&mut self) -> color_eyre::Result<()> {
        let mut errors = Vec::new();
        let names: Vec<_> = self.active_mounts.keys().cloned().collect();
        for name in names {
            if let Err(error) = self.disconnect(&name).await {
                errors.push(format!("{name}: {error:#}"));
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
        sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        },
        task::{Context, Poll, Waker},
    };

    use crate::{
        app::App,
        event::{AppEvent, Event},
        test_utils::MockMount,
    };
    use anymount::{
        Config, ConfigLookupError, ConfigMetadata, ConfigRepository,
        LoadedConfig, MountError,
        connected_mount::ConnectError,
        domain::{Mount, MountConfig},
        loaded_config::ConfigRecordId,
        storages::OneDriveConfig,
    };
    use anymount_test::MockConfigRepository;
    use ratatui::{Terminal, backend::TestBackend};

    use super::{
        AnymountMountService, MountService, OwnedConnection, OwnedMount,
    };

    fn owned(mount: MockMount) -> OwnedMount {
        let config = crate::app::MountConfig {
            name: mount.name().to_owned(),
            path: mount.root().to_path_buf(),
            storage_type: "original".to_owned(),
            is_connected: true,
            sign_in_required: false,
        };
        OwnedMount {
            mount: OwnedConnection::Fake(Box::new(mount)),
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

    fn workspace_repository()
    -> impl ConfigRepository<Record = LoadedConfig, RecordId = ConfigRecordId>
    + Send
    + Sync {
        TestCatalog::new(vec![("workspace", "/workspace")]).repository()
    }

    #[derive(Default)]
    struct TestCatalog {
        entries: Mutex<Vec<(&'static str, &'static str)>>,
        last_path: Mutex<Option<&'static str>>,
        reads: AtomicUsize,
        lookups: AtomicUsize,
    }

    impl TestCatalog {
        fn new(entries: Vec<(&'static str, &'static str)>) -> Arc<Self> {
            Arc::new(Self {
                entries: Mutex::new(entries),
                ..Self::default()
            })
        }

        fn repository(
            self: &Arc<Self>,
        ) -> impl ConfigRepository<
            Record = LoadedConfig,
            RecordId = ConfigRecordId,
        > + Send
        + Sync
        + use<> {
            let list = Arc::clone(self);
            let lookup = Arc::clone(self);
            MockConfigRepository(
                move || {
                    list.reads.fetch_add(1, Ordering::Relaxed);
                    list.entries
                        .lock()
                        .expect("catalog entries")
                        .iter()
                        .map(|&(name, path)| ConfigMetadata {
                            name: name.to_owned(),
                            path: path.into(),
                            storage_type: "onedrive".to_owned(),
                        })
                        .collect::<Vec<_>>()
                },
                move |name: &str| {
                    lookup.lookups.fetch_add(1, Ordering::Relaxed);
                    let entries =
                        lookup.entries.lock().expect("catalog entries");
                    let not_found = || ConfigLookupError::NotFound {
                        name: name.to_owned(),
                    };
                    let mut matches = entries
                        .iter()
                        .filter(|&&(candidate, _)| candidate == name);
                    let &(_, path) = matches.next().ok_or_else(not_found)?;
                    if matches.next().is_some() {
                        return Err(not_found());
                    }
                    let record =
                        LoadedConfig::new(config(name, path), name.to_owned())
                            .map_err(|_| ConfigLookupError::Invalid)?;
                    *lookup.last_path.lock().expect("lookup path") = Some(path);
                    Ok(record)
                },
            )
        }
    }

    #[tokio::test]
    async fn lists_an_empty_repository() {
        let catalog = Arc::new(TestCatalog::default());
        let service = AnymountMountService::new(catalog.repository());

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
        let catalog = Arc::new(TestCatalog::default());
        let mut service = AnymountMountService::new(catalog.repository());
        service.list().await.expect("first list");
        service.list().await.expect("second list");
        assert!(service.connect("missing").await.is_err());
        assert_eq!(catalog.reads.load(Ordering::Relaxed), 2);
        assert_eq!(catalog.lookups.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn listing_reflects_repository_changes() {
        let catalog = TestCatalog::new(vec![("first", "/first")]);
        let service = AnymountMountService::new(catalog.repository());

        assert_eq!(
            service.list().await.expect("list")[0].path,
            std::path::Path::new("/first")
        );
        *catalog.entries.lock().expect("catalog entries") =
            vec![("first", "/updated"), ("second", "/second")];
        let mounts = service.list().await.expect("refreshed list");
        assert_eq!(mounts[0].path, std::path::Path::new("/updated"));
        assert_eq!(mounts[1].name, "second");
        catalog.entries.lock().expect("catalog entries").clear();
        assert!(service.list().await.expect("empty list").is_empty());
    }

    #[tokio::test]
    async fn connecting_a_removed_configuration_fails() {
        let catalog = TestCatalog::new(vec![("first", "/first")]);
        let mut service = AnymountMountService::new(catalog.repository());
        catalog.entries.lock().expect("catalog entries").clear();

        let error = service.connect("first").await.expect_err("removed config");
        assert_eq!(
            error.to_string(),
            "configuration 'first' was not found or is ambiguous"
        );
    }

    #[tokio::test]
    async fn connecting_uses_the_latest_configuration() {
        let catalog =
            TestCatalog::new(vec![("first", "/old"), ("first", "/duplicate")]);
        let mut service = AnymountMountService::new(catalog.repository());
        let error = service
            .connect("first")
            .await
            .expect_err("ambiguous config");
        assert!(matches!(
            error.downcast_ref::<ConfigLookupError>(),
            Some(ConfigLookupError::NotFound { .. })
        ));

        *catalog.entries.lock().expect("catalog entries") =
            vec![("first", "/new")];
        let error = service
            .connect("first")
            .await
            .expect_err("unowned saved configuration");
        assert!(matches!(
            error.downcast_ref::<ConnectError>(),
            Some(ConnectError::Mount(MountError::Unowned))
        ));
        assert_eq!(
            *catalog.last_path.lock().expect("lookup path"),
            Some("/new")
        );
    }

    #[tokio::test]
    async fn cannot_disconnect_mount_not_connected_by_session() {
        let catalog = Arc::new(TestCatalog::default());
        let mut service = AnymountMountService::new(catalog.repository());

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
        let catalog = TestCatalog::new(vec![("workspace", "/workspace")]);
        let mut service = AnymountMountService::new(catalog.repository());
        assert!(!service.list().await.expect("list")[0].is_connected);
        state.connected.set(true);
        service
            .active_mounts
            .insert("workspace".to_owned(), owned(mount));
        catalog.entries.lock().expect("catalog entries")[0].1 = "/changed";
        let listed = service.list().await.expect("list");
        assert!(listed[0].is_connected);
        assert_eq!(listed[0].path, std::path::Path::new("/workspace"));
        assert_eq!(listed[0].storage_type, "original");
        catalog
            .entries
            .lock()
            .expect("catalog entries")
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
        catalog.entries.lock().expect("catalog entries").clear();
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
        assert_eq!(catalog.lookups.load(Ordering::Relaxed), 0);
        assert_eq!(state.drops.get(), 0);
    }

    #[tokio::test]
    async fn failed_disconnect_keeps_owner_for_retry() {
        let (mount, state) = MockMount::new("workspace", "/workspace");
        state.allow_disconnect();
        state.failure.set(Some("gated failure"));
        state.connected.set(true);
        let catalog = TestCatalog::new(vec![("workspace", "/updated")]);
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
            .expect_err("unowned saved configuration");
        assert!(matches!(
            error.downcast_ref::<ConnectError>(),
            Some(ConnectError::Mount(MountError::Unowned))
        ));
        assert_eq!(
            *catalog.last_path.lock().expect("lookup path"),
            Some("/updated")
        );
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
        app.events.send(AppEvent::Quit);
        let terminal =
            Terminal::new(TestBackend::new(80, 20)).expect("terminal");
        let mut run = std::pin::pin!(app.run(terminal));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(matches!(run.as_mut().poll(&mut cx), Poll::Pending));
        assert!(!sender.is_closed());
        assert_eq!(state.drops.get(), 0);
        state.allow_disconnect();
        assert!(matches!(run.as_mut().poll(&mut cx), Poll::Ready(Ok(()))));
        assert!(sender.is_closed());
        assert_eq!(state.disconnects.get(), 1);
        assert_eq!(state.drops.get(), 1);
    }

    #[tokio::test]
    async fn regression_failed_quit_keeps_owner_for_explicit_retry() {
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
        app.events.send(AppEvent::Quit);
        let terminal =
            Terminal::new(TestBackend::new(80, 20)).expect("terminal");
        let mut run = std::pin::pin!(app.run(terminal));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(matches!(run.as_mut().poll(&mut cx), Poll::Pending));
        assert!(!sender.is_closed());
        assert_eq!(first.drops.get() + second.drops.get(), 0);
        second.allow_disconnect();
        assert!(matches!(run.as_mut().poll(&mut cx), Poll::Pending));
        assert_eq!(first.disconnects.get(), 1);
        assert_eq!(first.drops.get(), 0);
        assert_eq!(second.disconnects.get(), 1);
        assert_eq!(second.drops.get(), 1);

        first.failure.set(None);
        sender
            .send(Ok(Event::App(AppEvent::Quit)))
            .expect("retry quit");
        assert!(matches!(run.as_mut().poll(&mut cx), Poll::Ready(Ok(()))));
        assert_eq!(first.disconnects.get(), 2);
        assert_eq!(second.disconnects.get(), 1);
        assert_eq!(first.drops.get(), 1);
    }
}

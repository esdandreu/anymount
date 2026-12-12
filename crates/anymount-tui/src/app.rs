use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use super::event::{AppEvent, Event, EventHandler};
use super::mount_service::MountService;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Terminal,
    backend::Backend,
    buffer::Buffer,
    layout::Rect,
    widgets::{Paragraph, StatefulWidget, Widget, Wrap},
};

use super::widgets::{MountItem, MountsList, MountsListState};

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct MountConfig {
    pub name: String,
    /// Local mount path.
    pub path: PathBuf,
    /// Storage backend kind.
    pub storage_type: String,
    /// Whether the mount is currently connected.
    pub is_connected: bool,
    pub sign_in_required: bool,
}

/// Application.
pub struct App<S> {
    /// Is the application running?
    pub running: bool,
    /// Event handler.
    pub events: EventHandler,
    /// List of configured mounts.
    pub mounts: Vec<MountConfig>,
    /// Stateful navigation for the mounts list.
    pub mounts_list: MountsListState,
    service: S,
    last_refresh: Instant,
    error: Option<String>,
    shutdown_error: Option<color_eyre::Report>,
}

impl<S> App<S>
where
    S: MountService,
{
    /// Constructs a new instance of [`App`].
    pub async fn new(service: S) -> color_eyre::Result<Self> {
        let mounts = service.list().await?;
        Ok(Self {
            running: true,
            events: EventHandler::new(),
            mounts,
            mounts_list: MountsListState::default(),
            service,
            last_refresh: Instant::now(),
            error: None,
            shutdown_error: None,
        })
    }

    /// Run the application's main loop.
    pub async fn run<B: Backend>(
        mut self,
        mut terminal: Terminal<B>,
    ) -> color_eyre::Result<()>
    where
        B::Error: Send + Sync + 'static,
    {
        let result: color_eyre::Result<()> = async {
            while self.running {
                terminal.draw(|frame| {
                    frame.render_widget(&mut self, frame.area())
                })?;
                self.handle_events().await?;
            }
            Ok(())
        }
        .await;
        if let Err(error) = result {
            drop(self.events);
            return match self.service.shutdown().await {
                Ok(()) => Err(error),
                Err(cleanup) => Err(error.wrap_err(format!(
                    "mount cleanup also failed: {cleanup:#}"
                ))),
            };
        }
        match self.shutdown_error {
            Some(error) => Err(error.wrap_err(
                "quit without confirming mount teardown or credential saves",
            )),
            None => Ok(()),
        }
    }

    async fn handle_events(&mut self) -> color_eyre::Result<()> {
        match self.events.next().await? {
            Event::Tick => {
                if self.shutdown_error.is_none() {
                    self.tick().await?;
                }
            }
            Event::Crossterm(event) => match event {
                crossterm::event::Event::Key(key_event)
                    if key_event.kind
                        == crossterm::event::KeyEventKind::Press =>
                {
                    self.handle_key_event(key_event)?
                }
                _ => {}
            },
            Event::App(app_event) => match app_event {
                AppEvent::Quit => self.quit().await,
                AppEvent::AbandonShutdown => {
                    if self.shutdown_error.is_some() {
                        self.running = false;
                    }
                }
                _ if self.shutdown_error.is_some() => {}
                AppEvent::SelectPrevious => self.select_previous(),
                AppEvent::SelectNext => self.select_next(),
                AppEvent::Connect => {
                    self.error = self
                        .connect_selected()
                        .await
                        .err()
                        .map(|error| format!("{error:#}"));
                }
                AppEvent::Disconnect => {
                    self.error = self
                        .disconnect_selected()
                        .await
                        .err()
                        .map(|error| format!("{error:#}"));
                }
                AppEvent::RetryRenewal => {
                    if let Some(mount) = self.selected_mount() {
                        self.error = (!mount.sign_in_required
                            && !self.service.retry_renewal(&mount.name))
                        .then(|| {
                            format!(
                                "No temporary credential failure to retry for '{}'.",
                                mount.name
                            )
                        });
                    }
                }
                AppEvent::Edit => {}
            },
        }
        Ok(())
    }

    /// Handles the key events and updates the state of [`App`].
    fn handle_key_event(
        &mut self,
        key_event: KeyEvent,
    ) -> color_eyre::Result<()> {
        match key_event.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.events.send(AppEvent::Quit)
            }
            KeyCode::Char('Q') => self.events.send(AppEvent::AbandonShutdown),
            KeyCode::Char('c' | 'C')
                if key_event.modifiers == KeyModifiers::CONTROL =>
            {
                self.events.send(AppEvent::Quit)
            }
            KeyCode::Up | KeyCode::Char('j') => {
                self.events.send(AppEvent::SelectPrevious)
            }
            KeyCode::Down | KeyCode::Char('k') => {
                self.events.send(AppEvent::SelectNext)
            }
            KeyCode::Right => self.events.send(AppEvent::Connect),
            KeyCode::Left => self.events.send(AppEvent::Disconnect),
            KeyCode::Char('r') => self.events.send(AppEvent::RetryRenewal),
            _ => {}
        }
        Ok(())
    }

    async fn tick(&mut self) -> color_eyre::Result<()> {
        if self.last_refresh.elapsed() >= Duration::from_secs(1) {
            self.refresh().await?;
        }
        Ok(())
    }

    async fn connect_selected(&mut self) -> color_eyre::Result<()> {
        let Some(mount) = self
            .mounts_list
            .selected()
            .and_then(|index| self.mounts.get(index))
        else {
            return Ok(());
        };
        if mount.is_connected {
            return Ok(());
        }
        self.service.connect(&mount.name).await?;
        self.refresh().await
    }

    async fn disconnect_selected(&mut self) -> color_eyre::Result<()> {
        let Some(name) = self.selected_mount_name() else {
            return Ok(());
        };
        self.service.disconnect(&name).await?;
        self.refresh().await
    }

    fn selected_mount(&self) -> Option<&MountConfig> {
        self.mounts_list
            .selected()
            .and_then(|index| self.mounts.get(index))
    }

    fn selected_mount_name(&self) -> Option<String> {
        self.selected_mount().map(|mount| mount.name.clone())
    }

    async fn refresh(&mut self) -> color_eyre::Result<()> {
        let selection = self.mounts_list.selected();
        let selected_name = selection
            .and_then(|index| self.mounts.get(index))
            .map(|mount| mount.name.as_str());
        let mounts = self.service.list().await?;
        let selection = match selection {
            Some(index) if index == self.mounts.len() => Some(mounts.len()),
            Some(_) => selected_name.and_then(|name| {
                mounts.iter().position(|mount| mount.name == name)
            }),
            None => None,
        };
        self.mounts = mounts;
        self.mounts_list.select(selection);
        self.last_refresh = Instant::now();
        Ok(())
    }

    async fn quit(&mut self) {
        self.shutdown_error = self.service.shutdown().await.err();
        self.running = self.shutdown_error.is_some();
    }

    /// Selects the next mount row.
    fn select_next(&mut self) {
        self.mounts_list.select_next(self.mounts.len());
    }

    /// Selects the previous mount in the list or the last one if no mount is selected.
    fn select_previous(&mut self) {
        self.mounts_list.select_previous(self.mounts.len());
    }
}

impl<S: MountService> Widget for &mut App<S> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if let Some(error) = &self.shutdown_error {
            Paragraph::new(format!(
                "Shutdown failed. q / Esc: retry. Shift-Q: abandon and exit \
                 (unsaved credentials may be lost).\n\n{error:#}"
            ))
            .wrap(Wrap { trim: true })
            .render(area, buf);
            return;
        }

        let sign_in_required = self
            .selected_mount()
            .filter(|mount| mount.sign_in_required)
            .or_else(|| {
                self.mounts.iter().find(|mount| mount.sign_in_required)
            });
        let recovery_height = if sign_in_required.is_some() {
            area.height.min(4)
        } else {
            0
        };
        let list_height = area
            .height
            .saturating_sub(recovery_height + u16::from(self.error.is_some()));
        // TODO if editing render a different component.
        let mounts = self
            .mounts
            .iter()
            .map(|m| MountItem {
                name: &m.name,
                path: m.path.as_path(),
                storage_type: &m.storage_type,
                is_connected: m.is_connected,
            })
            .collect::<Vec<_>>();
        let widget = MountsList {
            mounts: mounts.as_slice(),
        };
        let list_area = Rect {
            height: list_height,
            ..area
        };
        if let Some(mount) = sign_in_required {
            let name = &mount.name;
            Paragraph::new(format!(
                "Sign-in required for '{name}'. Disconnect (←), run \
                 `anymount auth NAME` for this mount in another terminal \
                 using the same config directory, then reconnect (→)."
            ))
            .wrap(Wrap { trim: true })
            .render(
                Rect {
                    y: area.y + list_height,
                    height: recovery_height,
                    ..area
                },
                buf,
            );
        }
        StatefulWidget::render(&widget, list_area, buf, &mut self.mounts_list);
        if let Some(error) = &self.error {
            let error_area = Rect {
                y: area.y + area.height.saturating_sub(1),
                height: area.height.min(1),
                ..area
            };
            Paragraph::new(error.as_str()).render(error_area, buf);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{App, MountConfig};
    use crate::test_utils::MockMountService;
    use ratatui::{Terminal, backend::TestBackend};

    fn mount(name: &str) -> MountConfig {
        MountConfig {
            name: name.to_owned(),
            path: PathBuf::from("/tmp/mnt"),
            storage_type: "local".to_owned(),
            is_connected: false,
            sign_in_required: false,
        }
    }

    #[tokio::test]
    async fn loads_mount_configs() {
        let app =
            App::new(MockMountService::new([mount("First"), mount("Second")]))
                .await
                .expect("application should be created");

        assert_eq!(app.mounts.len(), 2);
        assert_eq!(app.mounts[0].name, "First");
        assert_eq!(app.mounts[0].storage_type, "local");
        assert!(!app.mounts[0].is_connected);
    }

    #[tokio::test]
    async fn tick_refreshes_catalog_and_preserves_selection_by_name() {
        let mut app =
            App::new(MockMountService::new([mount("First"), mount("Second")]))
                .await
                .expect("application should be created");
        app.select_next();
        app.select_next();
        app.service.mounts =
            vec![mount("Second"), mount("First"), mount("Third")];
        app.last_refresh =
            std::time::Instant::now() - std::time::Duration::from_secs(2);

        app.tick().await.expect("refresh");

        assert_eq!(app.mounts.len(), 3);
        assert_eq!(app.selected_mount_name().as_deref(), Some("Second"));
        assert_eq!(app.mounts_list.selected(), Some(0));

        app.service.mounts = vec![mount("First")];
        app.last_refresh =
            std::time::Instant::now() - std::time::Duration::from_secs(2);
        app.tick().await.expect("refresh after removal");
        assert_eq!(app.mounts_list.selected(), None);
    }

    #[tokio::test]
    async fn refresh_preserves_add_row_selection() {
        let mut app = App::new(MockMountService::new([mount("First")]))
            .await
            .expect("application should be created");
        app.select_next();
        app.select_next();
        app.service.mounts.push(mount("Second"));

        app.refresh().await.expect("refresh");

        assert_eq!(app.mounts_list.selected(), Some(2));
    }

    #[tokio::test]
    async fn connects_selected_mount() {
        let mut app =
            App::new(MockMountService::new([mount("First"), mount("Second")]))
                .await
                .expect("application should be created");
        app.select_next();

        app.connect_selected()
            .await
            .expect("connect should succeed");

        assert_eq!(app.service.connected, ["First"]);
        assert!(app.mounts[0].is_connected);
    }

    #[tokio::test]
    async fn regression_repeated_connect_on_connected_mount_is_a_no_op() {
        let mut app = App::new(MockMountService::new([mount("First")]))
            .await
            .expect("application should be created");
        app.select_next();
        app.events.send(crate::event::AppEvent::Connect);
        app.events.send(crate::event::AppEvent::Connect);

        app.handle_events().await.expect("first connect");
        app.handle_events().await.expect("duplicate connect");

        assert_eq!(app.service.connected, ["First"]);
        assert!(app.mounts[0].is_connected);
    }

    #[tokio::test]
    async fn disconnects_selected_mount() {
        let mut connected_mount = mount("First");
        connected_mount.is_connected = true;
        let mut app = App::new(MockMountService::new([connected_mount]))
            .await
            .expect("application should be created");
        app.select_next();

        app.disconnect_selected()
            .await
            .expect("disconnect should succeed");

        assert_eq!(app.service.disconnected, ["First"]);
        assert!(!app.mounts[0].is_connected);
    }

    #[tokio::test]
    async fn failed_disconnect_is_shown_and_can_be_retried() {
        let mut connected = mount("First");
        connected.is_connected = true;
        let mut service = MockMountService::new([connected]);
        service.fail_disconnect = true;
        let mut app = App::new(service).await.expect("application");
        app.select_next();
        app.events.send(crate::event::AppEvent::Disconnect);
        app.handle_events().await.expect("handle failure");
        assert!(app.running);
        assert_eq!(app.error.as_deref(), Some("disconnect failed"));
        assert!(app.mounts[0].is_connected);
        app.service.fail_disconnect = false;
        app.events.send(crate::event::AppEvent::Disconnect);
        app.handle_events().await.expect("retry");
        assert!(app.error.is_none());
        assert!(!app.mounts[0].is_connected);
    }

    #[tokio::test]
    async fn reports_both_terminal_and_cleanup_errors() {
        let mut app = App::new(MockMountService::new([mount("First")]))
            .await
            .expect("application");
        app.service.fail_shutdown = true;
        app.events
            .sender()
            .send(Err(std::io::Error::other("terminal input failed").into()))
            .expect("terminal failure");
        let terminal =
            Terminal::new(TestBackend::new(80, 20)).expect("terminal");
        let error = app.run(terminal).await.expect_err("loop and cleanup fail");
        assert!(error.is::<std::io::Error>());
        let error = format!("{error:#}");
        assert!(error.contains("terminal input failed"));
        assert!(error.contains("shutdown failed"));
        assert!(error.contains("cleanup also failed"));
    }

    #[tokio::test]
    async fn test_mounts_list() {
        let mut service = MockMountService::new(
            [
                "Hello first",
                "Hello second",
                "Third",
                "Hello first",
                "Hello first",
            ]
            .map(mount),
        );
        service.mounts[1].is_connected = true;
        service.mounts[2].is_connected = true;
        let mut app = App::new(service)
            .await
            .expect("application should be created");
        let mut terminal = Terminal::new(TestBackend::new(80, 20))
            .expect("test terminal should be created");
        terminal
            .draw(|frame| frame.render_widget(&mut app, frame.area()))
            .expect("application should render");
        insta::with_settings!({ prepend_module_to_snapshot => false }, {
            insta::assert_snapshot!(terminal.backend());
        });
    }
}

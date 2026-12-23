use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use super::event::{AppEvent, Event, EventHandler};
use super::mount_service::MountService;

use anymount::domain::RetryRenewalOutcome;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Terminal,
    backend::Backend,
    buffer::Buffer,
    layout::Rect,
    widgets::{StatefulWidget, Widget},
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
    pub save_pending: bool,
    pub is_owned: bool,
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
    message: Option<String>,
    confirm_abandon: Option<String>,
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
            message: None,
            confirm_abandon: None,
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
        let result = async {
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
            return match self.service.shutdown().await {
                Ok(()) => Err(error),
                Err(cleanup) => Err(color_eyre::eyre::eyre!(
                    "{error:#}; cleanup also failed: {cleanup:#}"
                )),
            };
        }
        Ok(())
    }

    async fn handle_events(&mut self) -> color_eyre::Result<()> {
        match self.events.next()? {
            Event::Tick => self.tick().await?,
            Event::Crossterm(event) => match event {
                crossterm::event::Event::Key(key_event)
                    if key_event.kind
                        == crossterm::event::KeyEventKind::Press =>
                {
                    self.handle_key_event(key_event)?
                }
                _ => {}
            },
            Event::App(app_event) => {
                let result = match app_event {
                    AppEvent::SelectPrevious => {
                        self.confirm_abandon = None;
                        self.select_previous();
                        Ok(())
                    }
                    AppEvent::SelectNext => {
                        self.confirm_abandon = None;
                        self.select_next();
                        Ok(())
                    }
                    AppEvent::Quit => self.quit().await,
                    AppEvent::Connect => self.connect_selected().await,
                    AppEvent::Disconnect => self.disconnect_selected().await,
                    AppEvent::AbandonSave => self.abandon_selected().await,
                    AppEvent::RetryRenewal => {
                        self.confirm_abandon = None;
                        if let Some(name) = self.selected_mount_name() {
                            self.message = Some(
                                match self.service.retry_renewal(&name).await {
                                    RetryRenewalOutcome::Armed => "Next storage request may retry authorization renewal",
                                    RetryRenewalOutcome::SignInRequired => "Sign in again to restore authorization",
                                    RetryRenewalOutcome::NothingToRetry => "No authorization renewal to retry",
                                }.to_owned(),
                            );
                        }
                        Ok(())
                    }
                    AppEvent::Edit => Ok(()),
                };
                if let Err(error) = result {
                    self.message = Some(format!("{error:#}"));
                    self.refresh().await?;
                }
            }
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
            KeyCode::Char('a') => self.events.send(AppEvent::AbandonSave),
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
        self.confirm_abandon = None;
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
        self.message = None;
        self.refresh().await
    }

    async fn disconnect_selected(&mut self) -> color_eyre::Result<()> {
        self.confirm_abandon = None;
        let Some(name) = self.selected_mount_name() else {
            return Ok(());
        };
        self.service.disconnect(&name).await?;
        self.message = None;
        self.refresh().await
    }

    fn selected_mount_name(&self) -> Option<String> {
        self.mounts_list
            .selected()
            .and_then(|index| self.mounts.get(index))
            .map(|mount| mount.name.clone())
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

    async fn quit(&mut self) -> color_eyre::Result<()> {
        self.confirm_abandon = None;
        self.service.shutdown().await?;
        self.running = false;
        Ok(())
    }

    async fn abandon_selected(&mut self) -> color_eyre::Result<()> {
        let Some(mount) = self
            .mounts_list
            .selected()
            .and_then(|index| self.mounts.get(index))
        else {
            return Ok(());
        };
        if mount.is_connected || !mount.is_owned || !mount.save_pending {
            self.confirm_abandon = None;
            return Ok(());
        }
        let name = mount.name.clone();
        if self.confirm_abandon.as_deref() != Some(&name) {
            self.message = Some(format!(
                "Press a again to discard pending credentials for {name}"
            ));
            self.confirm_abandon = Some(name);
            return Ok(());
        }
        self.confirm_abandon = None;
        self.service.abandon_save(&name).await?;
        self.message = None;
        self.refresh().await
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

impl<S> Widget for &mut App<S> {
    fn render(self, area: Rect, buf: &mut Buffer) {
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
        let message = self.message.as_deref().or_else(|| {
            self.mounts_list.selected()
                .and_then(|index| self.mounts.get(index))
                .and_then(|mount| {
                    (mount.is_owned && !mount.is_connected && mount.save_pending)
                        .then_some("Pending credential save: left to retry, a twice to discard")
                })
        });
        if let Some(message) = message {
            let [list, notice] = ratatui::layout::Layout::vertical([
                ratatui::layout::Constraint::Min(0),
                ratatui::layout::Constraint::Length(2),
            ])
            .areas(area);
            StatefulWidget::render(&widget, list, buf, &mut self.mounts_list);
            Widget::render(
                ratatui::widgets::Paragraph::new(message),
                notice,
                buf,
            );
        } else {
            StatefulWidget::render(&widget, area, buf, &mut self.mounts_list);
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
            save_pending: false,
            is_owned: false,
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
    async fn reconnects_stopped_owned_mount() {
        let mut stopped = mount("First");
        stopped.is_owned = true;
        let mut app = App::new(MockMountService::new([stopped]))
            .await
            .expect("application should be created");
        app.select_next();
        app.events = crate::event::EventHandler::for_test();

        app.handle_key_event(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Right,
            crossterm::event::KeyModifiers::NONE,
        ))
        .expect("right arrow");
        app.handle_events().await.expect("reconnect");

        assert_eq!(app.service.connected, ["First"]);
        assert!(app.mounts[0].is_connected);
    }

    #[tokio::test]
    async fn retry_renewal_shows_next_steps() {
        let mut app = App::new(MockMountService::new([mount("First")]))
            .await
            .expect("app");
        app.select_next();
        app.events = crate::event::EventHandler::for_test();
        for (outcome, message) in [
            (
                anymount::domain::RetryRenewalOutcome::Armed,
                "Next storage request may retry authorization renewal",
            ),
            (
                anymount::domain::RetryRenewalOutcome::SignInRequired,
                "Sign in again to restore authorization",
            ),
            (
                anymount::domain::RetryRenewalOutcome::NothingToRetry,
                "No authorization renewal to retry",
            ),
        ] {
            app.service.retry_outcome = outcome;
            app.handle_key_event(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char('r'),
                crossterm::event::KeyModifiers::NONE,
            ))
            .expect("retry key");
            app.handle_events().await.expect("retry action");
            assert_eq!(app.message.as_deref(), Some(message));
            let mut terminal =
                Terminal::new(TestBackend::new(100, 10)).expect("terminal");
            terminal
                .draw(|frame| frame.render_widget(&mut app, frame.area()))
                .expect("render");
            assert!(terminal.backend().to_string().contains(message));
        }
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
    async fn quit_failure_keeps_ui_open_and_retry_finishes_cleanup() {
        let mut first = mount("First");
        first.is_connected = true;
        first.is_owned = true;
        let mut second = mount("Second");
        second.is_connected = true;
        second.is_owned = true;
        let mut service = MockMountService::new([first, second]);
        service.fail_shutdown_once = true;
        let mut app = App::new(service).await.expect("app");
        app.events = crate::event::EventHandler::for_test();
        app.events.send(crate::event::AppEvent::Quit);
        app.handle_events()
            .await
            .expect("failed quit remains interactive");
        assert!(app.running);
        assert!(
            app.message
                .as_deref()
                .expect("error")
                .contains("credential save failed")
        );
        assert!(app.mounts[0].save_pending);
        assert!(!app.mounts[0].is_connected);
        assert!(!app.mounts[1].is_owned);
        assert_eq!(app.service.stopped, ["First", "Second"]);

        let mut terminal =
            Terminal::new(TestBackend::new(80, 20)).expect("terminal");
        terminal
            .draw(|frame| frame.render_widget(&mut app, frame.area()))
            .expect("render error");
        app.events.send(crate::event::AppEvent::SelectNext);
        app.handle_events().await.expect("still accepts input");
        app.events.send(crate::event::AppEvent::Quit);
        app.handle_events().await.expect("retry quit");
        assert!(!app.running);
        assert_eq!(app.service.shutdown_attempts, 2);
        assert_eq!(app.service.stopped, ["First", "Second"]);
        assert!(!app.service.mounts[0].save_pending);
    }

    #[tokio::test]
    async fn abandoning_requires_two_actions_on_a_stopped_pending_save() {
        let mut row = mount("First");
        row.is_owned = true;
        row.save_pending = true;
        let mut app =
            App::new(MockMountService::new([row])).await.expect("app");
        app.select_next();
        app.abandon_selected().await.expect("confirmation");
        assert!(app.service.abandoned.is_empty());
        app.abandon_selected().await.expect("abandon");
        assert_eq!(app.service.abandoned, ["First"]);
        assert!(!app.mounts[0].save_pending);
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

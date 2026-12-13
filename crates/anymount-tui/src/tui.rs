//! Configures and runs the terminal user interface.

use std::path::PathBuf;

use anymount::config_repositories::ConfigDir;
use anymount::drivers::native_signal::NativeSignal;

use super::{app::App, mount_service::AnymountMountService};

/// Configures the anymount terminal user interface.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Tui {
    config_dir: Option<PathBuf>,
}

impl Tui {
    /// Creates a terminal interface using `config_dir`.
    ///
    /// A value of `None` selects the default anymount configuration directory.
    pub fn new(config_dir: Option<PathBuf>) -> Self {
        Self { config_dir }
    }

    /// Runs the terminal user interface.
    ///
    /// # Errors
    ///
    /// Returns an error when configuration, terminal setup, event handling, or
    /// mount teardown fails.
    pub async fn run(self) -> color_eyre::Result<()> {
        color_eyre::install()?;
        let signal = NativeSignal::new()?;
        let repository = self
            .config_dir
            .map_or_else(ConfigDir::default, ConfigDir::new);
        let service = AnymountMountService::new(repository);
        let mut app = App::new(service).await?;
        let terminal = ratatui::init();
        app.events.listen(signal);
        let result = app.run(terminal).await;
        ratatui::restore();
        result
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::Tui;

    #[test]
    fn stores_config_directory() {
        let path = PathBuf::from("/tmp/anymount-config");

        let tui = Tui::new(Some(path.clone()));

        assert_eq!(tui.config_dir, Some(path));
    }

    #[test]
    fn accepts_default_config_directory() {
        let tui = Tui::new(None);

        assert_eq!(tui.config_dir, None);
    }
}

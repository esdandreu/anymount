//! Configures and runs the terminal user interface.

use std::path::PathBuf;

use anymount::{config_repositories::ConfigDir, domain::ConnectorContext};

use super::{app::App, mount_service::AnymountMountService};

/// Configures the anymount terminal user interface.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Tui {
    config_dir: Option<PathBuf>,
    context: ConnectorContext,
}

impl Tui {
    /// Creates a terminal interface with application connector settings.
    ///
    /// A value of `None` selects the default anymount configuration directory.
    pub fn new(config_dir: Option<PathBuf>, context: ConnectorContext) -> Self {
        Self {
            config_dir,
            context,
        }
    }

    /// Runs the terminal user interface.
    ///
    /// # Errors
    ///
    /// Returns an error when configuration, terminal setup, or event handling
    /// fails.
    pub async fn run(self) -> color_eyre::Result<()> {
        color_eyre::install()?;
        let repository = self
            .config_dir
            .map_or_else(ConfigDir::default, ConfigDir::new);
        let service = AnymountMountService::new(repository, self.context);
        let app = App::new(service).await?;
        let terminal = ratatui::init();
        let result = app.run(terminal).await;
        ratatui::restore();
        result
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{ConnectorContext, Tui};

    #[test]
    fn stores_config_directory() {
        let path = PathBuf::from("/tmp/anymount-config");

        let tui = Tui::new(Some(path.clone()), ConnectorContext::default());

        assert_eq!(tui.config_dir, Some(path));
    }

    #[test]
    fn accepts_default_config_directory() {
        let tui = Tui::new(None, ConnectorContext::default());

        assert_eq!(tui.config_dir, None);
    }
}

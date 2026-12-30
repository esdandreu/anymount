use std::{env, path::PathBuf};

use crate::commands::connect::ConnectCommand;
use anymount::domain::ConnectorContext;
use clap::{Parser, Subcommand};
use color_eyre::eyre::eyre;

#[derive(Debug, Parser)]
#[command(name = "anymount")]
#[command(about = "Mount cloud storage providers as local filesystems", long_about = None)]
#[command(version)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,

    /// Enable verbose logging
    #[arg(short, long, global = true)]
    pub verbose: bool,

    /// Config directory override
    #[arg(short, long, global = true)]
    pub config_dir: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Connect a saved mount in the foreground
    Connect(ConnectCommand),
}

impl Cli {
    pub async fn run(self) -> color_eyre::Result<()> {
        let client_id = match env::var("ANYMOUNT_ONEDRIVE_CLIENT_ID") {
            Ok(client_id) => Some(client_id),
            Err(env::VarError::NotPresent) => None,
            Err(env::VarError::NotUnicode(_)) => {
                return Err(eyre!(
                    "ANYMOUNT_ONEDRIVE_CLIENT_ID must be valid Unicode"
                ));
            }
        };
        let context = ConnectorContext::new(client_id)?;
        match self.command {
            Some(Command::Connect(cmd)) => {
                cmd.execute(self.config_dir, &context).await
            }
            None => {
                anymount_tui::Tui::new(self.config_dir, context).run().await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_config_directory() {
        let cli = Cli::try_parse_from([
            "anymount",
            "--config-dir",
            "/tmp/anymount-config",
        ])
        .expect("parse should succeed");

        assert_eq!(cli.config_dir, Some(PathBuf::from("/tmp/anymount-config")));
    }

    #[test]
    fn connect_accepts_one_name_and_global_config_directory() {
        let cli = Cli::try_parse_from([
            "anymount",
            "connect",
            "demo",
            "--config-dir",
            "/tmp/config",
        ])
        .expect("parse should succeed");

        let Some(Command::Connect(command)) = cli.command else {
            panic!("expected connect command");
        };
        assert_eq!(command.name, "demo");
        assert_eq!(cli.config_dir, Some(PathBuf::from("/tmp/config")));
    }

    #[test]
    fn connect_rejects_missing_names_multiple_names_and_all() {
        for args in [
            &["anymount", "connect"][..],
            &["anymount", "connect", "demo", "other"],
            &["anymount", "connect", "--all"],
        ] {
            assert!(Cli::try_parse_from(args.iter().copied()).is_err());
        }
    }
}

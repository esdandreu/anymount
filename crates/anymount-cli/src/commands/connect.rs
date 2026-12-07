use anymount::connected_mount::{ConnectedMount, disconnect_all};
use anymount::{ConfigDir, ConfigRepository};
use clap::{Args, Subcommand};
use color_eyre::eyre::eyre;
use std::{
    future::Future,
    io::{self, BufRead, IsTerminal},
    sync::Arc,
    thread,
};

/// Connects configured mounts until the user presses Ctrl-C.
#[derive(Args, Debug, Clone)]
pub struct ConnectCommand {
    /// Connect all configured drivers.
    #[arg(long)]
    pub all: bool,

    #[command(subcommand)]
    pub action: Option<ConnectSubcommand>,
}

#[derive(Subcommand, Debug, Clone)]
pub enum ConnectSubcommand {
    /// Connect a configured driver by name (single token).
    #[command(external_subcommand)]
    Named(Vec<String>),
}

impl ConnectCommand {
    pub async fn execute(
        &self,
        config_dir: Option<std::path::PathBuf>,
    ) -> color_eyre::Result<()> {
        let repository: Arc<dyn ConfigRepository> = Arc::new(
            config_dir.map_or_else(ConfigDir::default, ConfigDir::new),
        );
        let configurations = self.configurations(repository.as_ref())?;
        if configurations.is_empty() {
            return Err(eyre!("no configured mounts"));
        }
        let mut mounts = Vec::with_capacity(configurations.len());
        let interrupt = tokio::signal::ctrl_c();
        tokio::pin!(interrupt);
        let result: color_eyre::Result<()> = async {
            for name in &configurations {
                let record = repository.find(name)?;
                let (mount, signal) = start_or_interrupt(
                    ConnectedMount::connect(&record, Arc::clone(&repository)),
                    &mut interrupt,
                )
                .await?;
                if let Some(mount) = mount {
                    mounts.push(mount);
                }
                if let Some(signal) = signal {
                    signal?;
                    return Ok(());
                }
                eprintln!("Connected '{}'. Press Ctrl-C to disconnect.", name);
            }
            let mut retries = renewal_requests()?;
            loop {
                tokio::select! {
                    signal = &mut interrupt => break Ok(signal?),
                    Some(()) = retries.recv() => {
                        let count = mounts.iter().filter(|mount| mount.retry_renewal()).count();
                        if count == 0 {
                            eprintln!("No temporary credential failures to retry.");
                        } else {
                            eprintln!("The next request will retry credentials on {count} mount(s).");
                        }
                    }
                }
            }
        }
        .await;
        let cleanup = disconnect_all(&mut mounts).await;
        match (result, cleanup) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(error), Ok(())) => Err(error),
            (Ok(()), Err(error)) => Err(error.into()),
            (Err(error), Err(cleanup)) => {
                Err(eyre!("{error:#}; cleanup also failed: {cleanup}"))
            }
        }
    }

    fn configurations(
        &self,
        repository: &dyn ConfigRepository,
    ) -> color_eyre::Result<Vec<String>> {
        match (self.all, &self.action) {
            (true, None) => {
                Ok(repository.list().map(|record| record.name).collect())
            }
            (true, Some(_)) => {
                Err(eyre!("--all cannot be combined with a subcommand"))
            }
            (false, None) => Err(eyre!("missing connect target")),
            (false, Some(ConnectSubcommand::Named(tokens))) => {
                let name = single_external_subcommand_name(tokens)?;
                Ok(vec![name.to_owned()])
            }
        }
    }
}

fn renewal_requests() -> io::Result<tokio::sync::mpsc::Receiver<()>> {
    let (sender, receiver) = tokio::sync::mpsc::channel(1);
    if io::stdin().is_terminal() {
        thread::Builder::new()
            .name("anymount-connect-input".to_owned())
            .spawn(move || {
                for line in io::stdin().lock().lines().map_while(Result::ok) {
                    if line.trim().eq_ignore_ascii_case("r")
                        && sender.blocking_send(()).is_err()
                    {
                        break;
                    }
                }
            })?;
        eprintln!(
            "Type r and press Enter to retry temporary credential failures."
        );
    }
    Ok(receiver)
}

async fn start_or_interrupt<T, E>(
    start: impl Future<Output = Result<T, E>>,
    mut interrupt: impl Future<Output = std::io::Result<()>> + Unpin,
) -> Result<(Option<T>, Option<std::io::Result<()>>), E> {
    let started = std::cell::Cell::new(false);
    tokio::pin!(start);
    let tracked = std::future::poll_fn(|context| {
        started.set(true);
        start.as_mut().poll(context)
    });
    tokio::pin!(tracked);
    tokio::select! {
        biased;
        signal = &mut interrupt => {
            let mount = if started.get() { Some(tracked.await?) } else { None };
            Ok((mount, Some(signal)))
        }
        result = &mut tracked => Ok((Some(result?), None)),
    }
}

fn single_external_subcommand_name(
    tokens: &[String],
) -> color_eyre::Result<&str> {
    match tokens {
        [name] => Ok(name),
        [] => Err(eyre!("missing connect target")),
        _ => Err(eyre!("connect target must be a single name")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn interrupt_during_startup_waits_for_the_owner() {
        use std::{
            cell::Cell,
            pin::pin,
            task::{Context, Poll, Waker},
        };

        let ready = Cell::new(false);
        let signalled = Cell::new(false);
        let startup = std::future::poll_fn(|_| {
            if ready.get() {
                Poll::Ready(Ok::<_, std::io::Error>("owner"))
            } else {
                Poll::Pending
            }
        });
        let interrupt = std::future::poll_fn(|_| {
            if signalled.get() {
                Poll::Ready(Ok(()))
            } else {
                Poll::Pending
            }
        });
        let mut interrupt = pin!(interrupt);
        let mut operation = pin!(start_or_interrupt(startup, &mut interrupt));
        let mut context = Context::from_waker(Waker::noop());
        assert!(matches!(
            operation.as_mut().poll(&mut context),
            Poll::Pending
        ));
        signalled.set(true);
        assert!(matches!(
            operation.as_mut().poll(&mut context),
            Poll::Pending
        ));
        ready.set(true);
        assert!(matches!(
            operation.as_mut().poll(&mut context),
            Poll::Ready(Ok((Some("owner"), Some(Ok(())))))
        ));
    }

    #[tokio::test]
    async fn interrupt_before_startup_skips_the_connection() {
        let started = std::cell::Cell::new(false);
        let result = start_or_interrupt(
            std::future::poll_fn(|_| {
                started.set(true);
                std::task::Poll::Ready(Ok::<_, std::io::Error>(()))
            }),
            std::future::ready(Ok(())),
        )
        .await
        .expect("interrupted");
        assert!(matches!(result, (None, Some(Ok(())))));
        assert!(!started.get());
    }

    #[test]
    fn connect_without_args_returns_error() {
        let cmd = ConnectCommand {
            all: false,
            action: None,
        };

        assert!(
            cmd.configurations(&ConfigDir::new("/missing".into()))
                .is_err()
        );
    }

    #[test]
    fn all_with_subcommand_returns_error() {
        let cmd = ConnectCommand {
            all: true,
            action: Some(ConnectSubcommand::Named(vec!["demo".to_owned()])),
        };

        assert!(
            cmd.configurations(&ConfigDir::new("/missing".into()))
                .is_err()
        );
    }

    #[test]
    fn named_connect_accepts_single_name() {
        let cmd = ConnectCommand {
            all: false,
            action: Some(ConnectSubcommand::Named(vec!["demo".to_owned()])),
        };

        assert_eq!(
            single_external_subcommand_name(match &cmd.action {
                Some(ConnectSubcommand::Named(tokens)) => tokens,
                None => panic!("missing target"),
            })
            .expect("single target"),
            "demo",
        );
    }

    #[test]
    fn named_connect_rejects_multiple_tokens() {
        let cmd = ConnectCommand {
            all: false,
            action: Some(ConnectSubcommand::Named(vec![
                "a".to_owned(),
                "b".to_owned(),
            ])),
        };

        assert!(
            cmd.configurations(&ConfigDir::new("/missing".into()))
                .is_err()
        );
    }
}

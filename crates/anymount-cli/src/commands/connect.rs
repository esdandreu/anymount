use std::{future::ready, io, path::PathBuf};

use anymount::{
    ConfigRepository, MountError,
    config_repositories::config_dir::ConfigDir,
    domain::{ConnectorContext, Mount},
    mount,
};
use clap::Args;
use color_eyre::eyre::WrapErr;

#[derive(Args, Debug)]
pub struct ConnectCommand {
    /// Name of the saved mount configuration.
    pub name: String,
}

impl ConnectCommand {
    pub async fn execute(
        self,
        config_dir: Option<PathBuf>,
        context: &ConnectorContext,
    ) -> color_eyre::Result<()> {
        let repository =
            config_dir.map_or_else(ConfigDir::default, ConfigDir::new);
        let config = repository.find(&self.name)?;
        run_foreground(mount(&config, context), tokio::signal::ctrl_c()).await
    }
}

async fn run_foreground(
    open: impl Future<Output = Result<Box<dyn Mount>, MountError>>,
    interrupt: impl Future<Output = io::Result<()>>,
) -> color_eyre::Result<()> {
    tokio::pin!(interrupt);
    // Register the Ctrl+C handler before polling native mount startup.
    tokio::select! {
        biased;
        result = &mut interrupt => return result.wrap_err("listen for Ctrl+C"),
        () = ready(()) => {}
    }

    // Let startup return its handle even if Ctrl+C arrives first.
    let mount = open.await?;
    eprintln!(
        "Connected {} at {}. Press Ctrl+C to disconnect.",
        mount.name(),
        mount.root().display(),
    );

    let stopped = interrupt.await.wrap_err("wait for Ctrl+C");
    mount.disconnect().await?;
    stopped
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, time::Duration};

    use anymount::domain::DisconnectMountError;
    use anymount_test::MockMount;
    use tokio::{sync::oneshot, time::timeout};

    use super::*;

    #[tokio::test]
    async fn finishes_open_and_disconnects_when_interrupted_during_startup() {
        let (mount, state) = MockMount::new("demo", "demo");
        state.connected.set(true);
        let (opening, started) = oneshot::channel();
        let (opened, finish_open) = oneshot::channel();
        let (stop, stopped) = oneshot::channel();
        let listening = Cell::new(false);
        let run = run_foreground(
            async {
                assert!(listening.get(), "interrupt registered before startup");
                opening.send(()).expect("wait for mount startup");
                finish_open.await.expect("release mount startup");
                Ok(Box::new(mount) as Box<dyn Mount>)
            },
            async {
                listening.set(true);
                stopped.await.expect("interrupt during startup");
                Ok(())
            },
        );

        let interrupt_then_finish = async {
            started.await.expect("mount started");
            stop.send(()).expect("signal the mount");
            tokio::task::yield_now().await;
            opened.send(()).expect("startup was not canceled");
            state.allow_disconnect();
        };
        let (result, ()) = timeout(Duration::from_secs(2), async {
            tokio::join!(run, interrupt_then_finish)
        })
        .await
        .expect("mount finished after interrupt");
        result.expect("disconnect succeeded");
        assert_eq!(state.disconnects.get(), 1);
        assert!(!state.connected.get());
    }

    #[tokio::test]
    async fn reports_disconnect_failure_after_interrupt() {
        let (mount, state) = MockMount::new("demo", "demo");
        state.failure.set(Some("test disconnect failure"));
        state.allow_disconnect();
        let result = run_foreground(
            ready(Ok(Box::new(mount) as Box<dyn Mount>)),
            async {
                tokio::task::yield_now().await;
                Ok(())
            },
        )
        .await;
        let error = result.expect_err("disconnect failed");
        assert!(error.downcast_ref::<DisconnectMountError>().is_some());
        assert_eq!(state.disconnects.get(), 1);
    }
}

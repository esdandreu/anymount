use std::io;

/// Receives process shutdown requests without losing them between waits.
#[derive(Debug)]
pub struct NativeSignal {
    #[cfg(unix)]
    interrupt: tokio::signal::unix::Signal,
    #[cfg(unix)]
    terminate: tokio::signal::unix::Signal,
    #[cfg(windows)]
    interrupt: tokio::signal::windows::CtrlC,
}

impl NativeSignal {
    /// Registers the native shutdown handlers.
    ///
    /// # Errors
    ///
    /// Returns an error if signal registration fails.
    pub fn new() -> io::Result<Self> {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            Ok(Self {
                interrupt: signal(SignalKind::interrupt())?,
                terminate: signal(SignalKind::terminate())?,
            })
        }
        #[cfg(windows)]
        {
            Ok(Self {
                interrupt: tokio::signal::windows::ctrl_c()?,
            })
        }
    }

    /// Waits for Ctrl-C, or SIGTERM on Unix.
    ///
    /// # Errors
    ///
    /// Returns an error if the signal channel closes.
    pub async fn recv(&mut self) -> io::Result<()> {
        #[cfg(unix)]
        let event = tokio::select! {
            event = self.interrupt.recv() => event,
            event = self.terminate.recv() => event,
        };
        #[cfg(windows)]
        let event = self.interrupt.recv().await;
        event.ok_or_else(|| io::Error::other("shutdown signal channel closed"))
    }
}

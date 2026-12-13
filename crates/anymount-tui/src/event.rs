use anymount::drivers::native_signal::NativeSignal;
use color_eyre::eyre::WrapErr;
use crossterm::event::{self, Event as CrosstermEvent};
use std::{
    thread,
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

/// The frequency at which tick events are emitted.
const TICK_FPS: f64 = 30.0;

/// Representation of all possible events.
#[derive(Clone, Debug)]
pub enum Event {
    /// An event that is emitted on a regular schedule.
    ///
    /// Use this event to run any code which has to run outside of being a direct response to a user
    /// event. e.g. polling exernal systems, updating animations, or rendering the UI based on a
    /// fixed frame rate.
    Tick,
    /// Crossterm events.
    ///
    /// These events are emitted by the terminal.
    Crossterm(CrosstermEvent),
    /// Application events.
    ///
    /// Use this event to emit custom events that are specific to your application.
    App(AppEvent),
}

/// Application events.
///
/// You can extend this enum with your own custom events.
#[derive(Clone, Debug)]
pub enum AppEvent {
    /// Move up in the list.
    SelectPrevious,
    /// Move down in the list.
    SelectNext,
    /// Connect the selected mount.
    Connect,
    /// Disconnect the selected mount.
    Disconnect,
    RetryRenewal,
    /// Edit the selected mount.
    Edit,
    /// Quit the application.
    Quit,
    AbandonShutdown,
}

/// Terminal event handler.
pub struct EventHandler {
    sender: mpsc::UnboundedSender<color_eyre::Result<Event>>,
    receiver: mpsc::UnboundedReceiver<color_eyre::Result<Event>>,
    signal: Option<NativeSignal>,
}

impl EventHandler {
    /// Constructs the application event queue.
    pub fn new() -> Self {
        let (sender, receiver) = mpsc::unbounded_channel();
        Self {
            sender,
            receiver,
            signal: None,
        }
    }

    pub fn listen(&mut self, signal: NativeSignal) {
        self.signal = Some(signal);
        let actor = EventThread::new(self.sender.clone());
        thread::spawn(move || {
            if let Err(error) = actor.run() {
                let _ = actor.sender.send(Err(error));
            }
        });
    }

    /// Receives an event or requests teardown on a native shutdown signal.
    ///
    /// # Errors
    ///
    /// Returns errors from terminal input or signal reception.
    pub async fn next(&mut self) -> color_eyre::Result<Event> {
        let event = if let Some(signal) = &mut self.signal {
            tokio::select! {
                result = signal.recv() => {
                    result.wrap_err("failed to receive shutdown signal")?;
                    return Ok(Event::App(AppEvent::Quit));
                }
                event = self.receiver.recv() => event,
            }
        } else {
            self.receiver.recv().await
        };
        event.ok_or_else(|| color_eyre::eyre::eyre!("event queue closed"))?
    }

    /// Queue an app event to be sent to the event receiver.
    ///
    /// This is useful for sending events to the event handler which will be processed by the next
    /// iteration of the application's event loop.
    pub fn send(&mut self, app_event: AppEvent) {
        let _ = self.sender.send(Ok(Event::App(app_event)));
    }

    #[cfg(test)]
    pub fn sender(&self) -> mpsc::UnboundedSender<color_eyre::Result<Event>> {
        self.sender.clone()
    }
}

/// A thread that handles reading crossterm events and emitting tick events on a regular schedule.
struct EventThread {
    /// Event sender channel.
    sender: mpsc::UnboundedSender<color_eyre::Result<Event>>,
}

impl EventThread {
    /// Constructs a new instance of [`EventThread`].
    fn new(sender: mpsc::UnboundedSender<color_eyre::Result<Event>>) -> Self {
        Self { sender }
    }

    /// Runs the event thread.
    ///
    /// This function emits tick events at a fixed rate and polls for crossterm events in between.
    fn run(&self) -> color_eyre::Result<()> {
        let tick_interval = Duration::from_secs_f64(1.0 / TICK_FPS);
        let mut last_tick = Instant::now();
        loop {
            let timeout = tick_interval.saturating_sub(last_tick.elapsed());
            if timeout == Duration::ZERO {
                last_tick = Instant::now();
                self.sender.send(Ok(Event::Tick))?;
            }
            if event::poll(timeout)
                .wrap_err("failed to poll for crossterm events")?
            {
                let event =
                    event::read().wrap_err("failed to read crossterm event")?;
                self.sender.send(Ok(Event::Crossterm(event)))?;
            }
        }
    }
}

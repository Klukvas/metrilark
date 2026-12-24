//! Graceful shutdown on SIGTERM (Docker stop) or Ctrl-C.
//!
//! On Unix [`Shutdown::install`] registers the handlers before it returns, so
//! before anything binds: a signal during start-up is not lost and is logged
//! once. Registering them inside the spawned listener task instead left a
//! window, until a runtime thread first polled that task, in which SIGTERM
//! still had its default action and killed the process without a drain.
//! Elsewhere the Ctrl-C registration is still lazy, inside the listener task.
//!
//! A signal that arrives before `install` is called still gets the default
//! action, so nothing that needs a drain is started before it.

use tokio::sync::watch;

/// Subscribers learn that the process is stopping. Cheap to clone.
#[derive(Debug, Clone)]
pub struct Shutdown {
    receiver: watch::Receiver<bool>,
}

impl Shutdown {
    /// Registers the signal handlers now and returns a handle to wait on.
    /// Must be called inside a Tokio runtime.
    pub fn install() -> Self {
        let signals = Signals::register();
        let (sender, receiver) = watch::channel(false);
        tokio::spawn(async move {
            signals.received().await;
            // Every receiver may already be gone during shutdown; that is fine.
            let _ = sender.send(true);
        });
        Self { receiver }
    }

    /// A handle that fires when `trigger` resolves; for tests.
    pub fn on(trigger: impl Future<Output = ()> + Send + 'static) -> Self {
        let (sender, receiver) = watch::channel(false);
        tokio::spawn(async move {
            trigger.await;
            let _ = sender.send(true);
        });
        Self { receiver }
    }

    /// Whether shutdown has been requested by now.
    pub fn is_requested(&self) -> bool {
        *self.receiver.borrow()
    }

    /// Resolves once shutdown has been requested.
    pub async fn requested(mut self) {
        // An error means the sender is gone, which only happens after it sent.
        let _ = self.receiver.wait_for(|stopping| *stopping).await;
    }
}

/// The registered handlers. One that cannot be registered is logged and
/// never fires; the other still does.
#[cfg(unix)]
struct Signals {
    interrupt: Option<tokio::signal::unix::Signal>,
    terminate: Option<tokio::signal::unix::Signal>,
}

#[cfg(unix)]
impl Signals {
    fn register() -> Self {
        use tokio::signal::unix::{SignalKind, signal};
        let interrupt = signal(SignalKind::interrupt())
            .map_err(|error| tracing::error!(%error, "cannot listen for Ctrl-C"))
            .ok();
        let terminate = signal(SignalKind::terminate())
            .map_err(|error| tracing::error!(%error, "cannot listen for SIGTERM"))
            .ok();
        Self {
            interrupt,
            terminate,
        }
    }

    async fn received(self) {
        tokio::select! {
            () = next(self.interrupt) => tracing::info!("received Ctrl-C, shutting down"),
            () = next(self.terminate) => tracing::info!("received SIGTERM, shutting down"),
        }
    }
}

#[cfg(unix)]
async fn next(stream: Option<tokio::signal::unix::Signal>) {
    match stream {
        Some(mut stream) => {
            stream.recv().await;
        }
        None => std::future::pending::<()>().await,
    }
}

#[cfg(not(unix))]
struct Signals;

#[cfg(not(unix))]
impl Signals {
    fn register() -> Self {
        Self
    }

    async fn received(self) {
        if let Err(error) = tokio::signal::ctrl_c().await {
            tracing::error!(%error, "cannot listen for Ctrl-C");
            std::future::pending::<()>().await;
        }
        tracing::info!("received Ctrl-C, shutting down");
    }
}

//! Graceful shutdown on SIGTERM (Docker stop) or Ctrl-C.
//!
//! One listener task per process, started before anything binds, so a signal
//! during start-up is not lost and is logged once.

use tokio::sync::watch;

/// Subscribers learn that the process is stopping. Cheap to clone.
#[derive(Debug, Clone)]
pub struct Shutdown {
    receiver: watch::Receiver<bool>,
}

impl Shutdown {
    /// Installs the signal handlers now and returns a handle to wait on.
    pub fn install() -> Self {
        let (sender, receiver) = watch::channel(false);
        tokio::spawn(async move {
            signal().await;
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

    /// Resolves once shutdown has been requested.
    pub async fn requested(mut self) {
        // An error means the sender is gone, which only happens after it sent.
        let _ = self.receiver.wait_for(|stopping| *stopping).await;
    }
}

async fn signal() {
    let ctrl_c = async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            tracing::error!(%error, "cannot listen for Ctrl-C");
            std::future::pending::<()>().await;
        }
    };

    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut stream) => {
                stream.recv().await;
            }
            Err(error) => {
                tracing::error!(%error, "cannot listen for SIGTERM");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => tracing::info!("received Ctrl-C, shutting down"),
        () = terminate => tracing::info!("received SIGTERM, shutting down"),
    }
}

//! The `fake-provider` process (4-04 S5, A2-4): a payment provider for tests
//! and the local stand, compiled only with the `fake-provider` feature of
//! this crate (D-4), so the library and the release graph stay without an
//! HTTP server. The API reaches it through `metrilark_billing::fake`.
//!
//! On start it prints one JSON line
//! `{"message":"listening","listener":"fake-provider","local_addr":…}` —
//! the form [`crate::Process::listener_addr`] waits for.

pub mod config;
pub mod delivery;
pub mod ledger;
mod page;
pub mod receiver;
pub mod routes;
#[cfg(test)]
mod tests;

use config::Config;
use std::io::Write;
use std::net::SocketAddr;
use std::process::ExitCode;
use tokio::net::TcpListener;

/// The name in the `listening` line.
pub const LISTENER: &str = "fake-provider";

/// Binds, starts the webhook worker and serves until `shutdown` resolves.
pub async fn serve(
    config: Config,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let (listener, router) = bind(config).await?;
    announce(listener.local_addr()?);
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown)
        .await
}

/// The bound listener and the app, with the delivery worker running.
pub async fn bind(config: Config) -> std::io::Result<(TcpListener, axum::Router)> {
    let listener = TcpListener::bind(config.listen).await?;
    let (outbox, worker) = delivery::Outbox::start(config.webhook_url, config.signing_key);
    tokio::spawn(worker.run());
    Ok((listener, routes::router(routes::AppState::new(outbox))))
}

fn announce(local_addr: SocketAddr) {
    let line = serde_json::json!({
        "message": "listening",
        "listener": LISTENER,
        "local_addr": local_addr.to_string(),
    });
    // Without stdout nobody can find the port; the serve loop still runs.
    let _ = writeln!(std::io::stdout().lock(), "{line}");
}

/// Entry point of the binary: 78 (EX_CONFIG) on a configuration error, 1 if
/// the listener fails, 0 after SIGTERM or Ctrl-C.
pub async fn main() -> ExitCode {
    let config = match Config::from_lookup(|name| std::env::var(name).ok()) {
        Ok(config) => config,
        Err(error) => {
            let _ = writeln!(std::io::stderr().lock(), "fake-provider: {}", error.0);
            return ExitCode::from(78);
        }
    };
    match serve(config, stop_signal()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(
                std::io::stderr().lock(),
                "fake-provider: listener failed: {}",
                error.kind()
            );
            ExitCode::FAILURE
        }
    }
}

async fn stop_signal() {
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut stream) => {
                stream.recv().await;
            }
            // No SIGTERM handler: Ctrl-C still stops the process.
            Err(_) => std::future::pending().await,
        }
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        () = terminate => {}
    }
}

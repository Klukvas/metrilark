//! Our own ERROR events, sent to Sentry after redaction (ADR-0012).
//!
//! No Sentry client, integration or scope is involved: an event is built from
//! an allow-list of already redacted log fields ([`event`]) and handed to the
//! transport, so nothing can be attached on the way. The transport has a
//! bounded queue on its own thread; a full queue drops the report.

mod event;
mod throttle;

#[cfg(test)]
mod tests;

use std::fmt;
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use sentry::transports::UreqHttpTransportOptions;
use sentry::types::Dsn;
use sentry::{ClientOptions, Transport, TransportOptions};
use serde_json::Value;
use ureq::tls::{TlsConfig, TlsProvider};

use self::event::Origin;
use self::throttle::Throttle;
use crate::config::Settings;
use crate::deploy::DeployEnv;

/// The longest one request to Sentry may take, connect and TLS included.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a stopping process waits for queued reports. Small: the drain
/// already uses most of the container's stop timeout.
const SHUTDOWN_FLUSH_TIMEOUT: Duration = Duration::from_secs(1);

/// Cheap to clone; all clones share one queue and one rate cap.
#[derive(Clone)]
pub struct ErrorReporter {
    inner: Arc<Inner>,
}

struct Inner {
    transport: Arc<dyn Transport>,
    origin: Origin,
    throttle: Mutex<Throttle>,
}

impl fmt::Debug for ErrorReporter {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ErrorReporter")
            .finish_non_exhaustive()
    }
}

impl ErrorReporter {
    /// `None` when `sentry.dsn` is `off`: nothing is built or started.
    pub fn from_settings(
        settings: &Settings,
        service: &'static str,
        version: &str,
    ) -> Option<Self> {
        let dsn = settings.sentry.dsn()?;
        let origin = Origin {
            service,
            release: settings
                .sentry
                .release()
                .map_or_else(|| format!("metrilark@{version}"), str::to_owned),
            environment: environment_label(settings.env),
        };
        Some(Self::with_transport(http_transport(dsn)?, origin))
    }

    fn with_transport(transport: Arc<dyn Transport>, origin: Origin) -> Self {
        Self {
            inner: Arc::new(Inner {
                transport,
                origin,
                throttle: Mutex::new(Throttle::default()),
            }),
        }
    }

    /// Queues one redacted log event. Never blocks and never panics: it also
    /// runs inside the panic hook.
    pub(super) fn report(&self, safe: &Value) {
        let fingerprint = event::fingerprint(safe);
        let allowed = self
            .inner
            .throttle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .allow(fingerprint.clone(), Instant::now());
        if allowed {
            let event = event::build(safe, &self.inner.origin, fingerprint);
            self.inner.transport.send_envelope(event.into());
        }
    }

    /// Flushes the queue when the returned guard is dropped.
    pub fn flush_on_drop(self) -> FlushOnDrop {
        FlushOnDrop(self)
    }

    /// Waits at most [`SHUTDOWN_FLUSH_TIMEOUT`]. The transport's own flush
    /// can outlast its timeout while the queue is full, so it runs on a
    /// thread this one only waits for.
    fn flush(&self) -> bool {
        let transport = Arc::clone(&self.inner.transport);
        let (done, finished) = sync_channel(1);
        let spawned = std::thread::Builder::new()
            .name("sentry-flush".to_owned())
            .spawn(move || {
                let _ = done.send(transport.flush(SHUTDOWN_FLUSH_TIMEOUT));
            });
        spawned.is_ok()
            && finished
                .recv_timeout(SHUTDOWN_FLUSH_TIMEOUT)
                .unwrap_or(false)
    }
}

/// Gives queued reports a bounded chance to leave before the process ends.
#[derive(Debug)]
#[must_use]
pub struct FlushOnDrop(ErrorReporter);

impl Drop for FlushOnDrop {
    fn drop(&mut self) {
        if !self.0.flush() {
            tracing::warn!("error reports not delivered before shutdown");
        }
    }
}

/// An unset environment is reported as such, never guessed.
fn environment_label(environment: Option<DeployEnv>) -> &'static str {
    environment.map_or("unset", |env| env.name())
}

/// rustls on ring, a hard timeout, no redirects and no proxy from the
/// environment.
fn http_transport(dsn: Dsn) -> Option<Arc<dyn Transport>> {
    let mut client = ClientOptions::default();
    client.dsn = Some(dsn);
    let options = TransportOptions::try_from_client_options(&client)?;
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(REQUEST_TIMEOUT))
        .max_redirects(0)
        .proxy(None)
        .tls_config(TlsConfig::builder().provider(TlsProvider::Rustls).build())
        .build()
        .new_agent();
    Some(Arc::new(
        UreqHttpTransportOptions::from(options)
            .with_agent(agent)
            .build(),
    ))
}

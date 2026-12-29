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
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use sentry::transports::UreqHttpTransportOptions;
use sentry::types::Dsn;
use sentry::{ClientOptions, Transport, TransportOptions};
use serde_json::Value;
use ureq::middleware::{Middleware, MiddlewareNext};
use ureq::tls::{TlsConfig, TlsProvider};
use ureq::{Body, SendBody, http};

use self::event::Origin;
use self::throttle::Throttle;
use crate::config::{ReportingSettings, SentrySettings, Settings};
use crate::deploy::DeployEnv;

/// The longest one request to Sentry may take, connect and TLS included.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a stopping process waits for queued reports. Small: the drain
/// already uses most of the container's stop timeout.
const SHUTDOWN_FLUSH_TIMEOUT: Duration = Duration::from_secs(1);
/// How long the operator's delivery check waits. Above [`REQUEST_TIMEOUT`],
/// so a slow first handshake is not reported as a failed delivery.
const CHECK_TIMEOUT: Duration = REQUEST_TIMEOUT.saturating_add(Duration::from_secs(1));

/// Cheap to clone; all clones share one queue and one rate cap.
#[derive(Clone)]
pub struct ErrorReporter {
    inner: Arc<Inner>,
}

struct Inner {
    transport: Arc<dyn Transport>,
    origin: Origin,
    throttle: Mutex<Throttle>,
    answer: Answer,
}

/// The HTTP status the receiver gave the last request; `0` before one.
#[derive(Clone, Default)]
struct Answer(Arc<AtomicU16>);

impl Middleware for Answer {
    fn handle(
        &self,
        request: http::Request<SendBody<'_>>,
        next: MiddlewareNext<'_>,
    ) -> Result<http::Response<Body>, ureq::Error> {
        let response = next.handle(request)?;
        self.0.store(response.status().as_u16(), Ordering::Relaxed);
        Ok(response)
    }
}

/// What became of the reports queued so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    Accepted,
    /// The receiver answered with this HTTP status.
    Refused(u16),
    /// No answer within the shutdown timeout, or no connection at all.
    NotDelivered,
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
        let origin = origin_of(&settings.sentry, settings.env, service, version);
        Self::over_http(dsn, origin)
    }

    /// The reporter of the operator's delivery check, service `cli`, from a
    /// configuration that loaded no other section.
    pub fn for_check(settings: &ReportingSettings, version: &str) -> Option<Self> {
        let dsn = settings.sentry.dsn()?;
        let origin = check_origin(settings, version);
        Self::over_http(dsn, origin)
    }

    fn over_http(dsn: Dsn, origin: Origin) -> Option<Self> {
        let answer = Answer::default();
        let transport = http_transport(dsn, answer.clone())?;
        Some(Self::new(transport, origin, answer))
    }

    #[cfg(test)]
    fn with_transport(transport: Arc<dyn Transport>, origin: Origin) -> Self {
        Self::new(transport, origin, Answer::default())
    }

    fn new(transport: Arc<dyn Transport>, origin: Origin, answer: Answer) -> Self {
        Self {
            inner: Arc::new(Inner {
                transport,
                origin,
                throttle: Mutex::new(Throttle::default()),
                answer,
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

    /// Waits at most [`CHECK_TIMEOUT`] for the queued reports, then says
    /// what the receiver answered. A flushed queue alone proves nothing: the
    /// transport drops a refused report silently.
    pub fn delivery(&self) -> Delivery {
        if !self.flush(CHECK_TIMEOUT) {
            return Delivery::NotDelivered;
        }
        match self.inner.answer.0.load(Ordering::Relaxed) {
            0 => Delivery::NotDelivered,
            200..=299 => Delivery::Accepted,
            status => Delivery::Refused(status),
        }
    }

    /// Flushes the queue when the returned guard is dropped.
    pub fn flush_on_drop(self) -> FlushOnDrop {
        FlushOnDrop(self)
    }

    /// Waits at most `timeout`. The transport's own flush
    /// can outlast its timeout while the queue is full, so it runs on a
    /// thread this one only waits for.
    fn flush(&self, timeout: Duration) -> bool {
        let transport = Arc::clone(&self.inner.transport);
        let (done, finished) = sync_channel(1);
        let spawned = std::thread::Builder::new()
            .name("sentry-flush".to_owned())
            .spawn(move || {
                let _ = done.send(transport.flush(timeout));
            });
        spawned.is_ok() && finished.recv_timeout(timeout).unwrap_or(false)
    }
}

/// Gives queued reports a bounded chance to leave before the process ends.
#[derive(Debug)]
#[must_use]
pub struct FlushOnDrop(ErrorReporter);

impl Drop for FlushOnDrop {
    fn drop(&mut self) {
        if !self.0.flush(SHUTDOWN_FLUSH_TIMEOUT) {
            tracing::warn!("error reports not delivered before shutdown");
        }
    }
}

/// Logs the one synthetic error of the operator's delivery check, so it takes
/// the path of any other error: redaction, allow-list, rate cap, transport.
pub(super) fn log_check_event() {
    tracing::error!(code = "sentry_check", "error reporting check event");
}

fn origin_of(
    sentry: &SentrySettings,
    environment: Option<DeployEnv>,
    service: &'static str,
    version: &str,
) -> Origin {
    Origin {
        service,
        release: sentry
            .release()
            .map_or_else(|| format!("metrilark@{version}"), str::to_owned),
        environment: environment_label(environment),
    }
}

fn check_origin(settings: &ReportingSettings, version: &str) -> Origin {
    origin_of(&settings.sentry, settings.env, "cli", version)
}

/// An unset environment is reported as such, never guessed.
fn environment_label(environment: Option<DeployEnv>) -> &'static str {
    environment.map_or("unset", |env| env.name())
}

/// rustls on ring, a hard timeout, no redirects and no proxy from the
/// environment.
fn http_transport(dsn: Dsn, answer: Answer) -> Option<Arc<dyn Transport>> {
    let mut client = ClientOptions::default();
    client.dsn = Some(dsn);
    let options = TransportOptions::try_from_client_options(&client)?;
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(REQUEST_TIMEOUT))
        .max_redirects(0)
        .proxy(None)
        .middleware(answer)
        .tls_config(TlsConfig::builder().provider(TlsProvider::Rustls).build())
        .build()
        .new_agent();
    Some(Arc::new(
        UreqHttpTransportOptions::from(options)
            .with_agent(agent)
            .build(),
    ))
}

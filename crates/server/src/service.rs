//! Start-up and shutdown shared by every binary: configuration, logging,
//! listeners, then a bounded drain on SIGTERM. Configuration errors stop the
//! process with `EX_CONFIG` before anything binds.

use std::io::Write as _;
use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::Router;
use metrics_exporter_prometheus::PrometheusHandle;
use metrilark_core::config::{ConfigError, Settings};
use metrilark_core::health::{Probe, Readiness};
#[cfg(test)]
use metrilark_core::secret::SecretError;
use metrilark_core::shutdown::Shutdown;
use metrilark_core::telemetry::error::SafeLogError;
#[cfg(test)]
use metrilark_core::telemetry::error::{SchemaField, SchemaSegment};
use metrilark_core::telemetry::{ErrorReporter, FlushOnDrop, TelemetryError};

use crate::metrics::{install_recorder, with_http_metrics};
use crate::{bind, ops_router_with_drain, with_request_tracing};

/// Exit code for an invalid configuration (`EX_CONFIG` from sysexits.h).
pub const EXIT_CONFIG: u8 = 78;

/// How long in-flight requests may finish after SIGTERM. Below Docker's
/// default 10 s stop timeout, so the process exits on its own terms.
pub const DRAIN_TIMEOUT: Duration = Duration::from_secs(8);

/// Time between `/readyz` turning 503 and the listeners closing, so a
/// balancer's next probe sees the drain first. Counts against
/// [`DRAIN_TIMEOUT`].
pub const DRAIN_NOTICE: Duration = Duration::from_secs(1);

/// Join budget for [`Components::post_drain_jobs`] after listeners finish.
/// Separate from [`DRAIN_TIMEOUT`] so a full listener drain cannot starve the
/// final ingest outcome flush (`SHUTDOWN_DRAIN + REPORT_TIMEOUT` = 6 s).
pub const POST_DRAIN_TIMEOUT: Duration = Duration::from_secs(6);

/// A job is built without spawning and starts only after listeners bind.
pub type Job = Box<
    dyn FnOnce(Shutdown) -> std::pin::Pin<Box<dyn Future<Output = Result<(), ()>> + Send>> + Send,
>;

pub struct Components {
    pub probes: Vec<Arc<dyn Probe>>,
    pub public: Option<(SocketAddr, Router)>,
    pub routes: Vec<&'static str>,
    pub jobs: Vec<Job>,
    /// Stopped only after listeners finish draining. Use for work that must
    /// still observe in-flight requests after SIGTERM (ingest outcome flush).
    pub post_drain_jobs: Vec<Job>,
}
impl std::fmt::Debug for Components {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Components")
            .field("routes", &self.routes)
            .field("jobs", &self.jobs.len())
            .field("post_drain_jobs", &self.post_drain_jobs.len())
            .finish_non_exhaustive()
    }
}

/// An asynchronous prebind check, built without spawning any background work.
pub type StartupCheck = std::pin::Pin<Box<dyn Future<Output = Result<(), &'static str>> + Send>>;

/// Components with dependency invariants checked before any listener binds.
pub struct CheckedComponents {
    pub components: Components,
    pub startup: StartupCheck,
}

impl std::fmt::Debug for CheckedComponents {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CheckedComponents")
            .field("components", &self.components)
            .finish_non_exhaustive()
    }
}

impl From<Components> for CheckedComponents {
    fn from(components: Components) -> Self {
        Self {
            components,
            startup: Box::pin(async { Ok(()) }),
        }
    }
}

fn configuration_refusal(code: &'static str) -> ExitCode {
    let safe = SafeLogError::new(code, &[]).expect("static configuration diagnostic");
    let _ = writeln!(std::io::stderr().lock(), "configuration: {}", safe.as_str());
    tracing::error!(code, error = safe.as_str(), "invalid configuration");
    ExitCode::from(EXIT_CONFIG)
}

#[derive(Debug, Clone, Copy)]
pub struct Spec<C = Components> {
    pub name: &'static str,
    pub version: &'static str,
    /// One fallible composition owns the clients, probes, router and jobs.
    pub build: fn(&Settings) -> Result<C, &'static str>,
    pub ops_addr: fn(&Settings) -> SocketAddr,
}

/// Installs payload-free panic reporting before Tokio reads runtime environment.
pub fn run<C: Into<CheckedComponents>>(spec: Spec<C>) -> ExitCode {
    metrilark_core::telemetry::install_panic_hook();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(_) => {
            eprintln!("runtime initialization failed");
            return ExitCode::FAILURE;
        }
    };
    runtime.block_on(main(spec))
}

/// The whole `main` of a binary.
pub async fn main<C: Into<CheckedComponents>>(spec: Spec<C>) -> ExitCode {
    // `_flush` lives to the end of `main`, a panic's unwinding included.
    let (settings, _flush) = match bootstrap(spec.name, spec.version) {
        Ok(started) => started,
        Err(code) => return code,
    };
    let components = match (spec.build)(&settings) {
        Ok(components) => components,
        Err(error) => {
            return configuration_refusal(error);
        }
    };
    let CheckedComponents {
        components,
        startup,
    } = components.into();
    if let Err(code) = startup.await {
        return configuration_refusal(code);
    }
    let metrics = match install_recorder() {
        Ok(handle) => handle,
        Err(_) => {
            tracing::error!(
                code = "metrics_recorder_failed",
                "cannot install the metrics recorder"
            );
            return ExitCode::FAILURE;
        }
    };
    let service = Service {
        name: spec.name,
        public: components.public,
        routes: components.routes,
        jobs: components.jobs,
        post_drain_jobs: components.post_drain_jobs,
        ops_addr: (spec.ops_addr)(&settings),
        readiness: Readiness::new(components.probes, settings.readiness.probe_timeout()),
        metrics: Some(metrics),
        drain_timeout: DRAIN_TIMEOUT,
        drain_notice: DRAIN_NOTICE,
        post_drain_timeout: POST_DRAIN_TIMEOUT,
    };
    match service.run(Shutdown::install()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => {
            tracing::error!(
                service = spec.name,
                code = "service_failed",
                "service stopped with an error"
            );
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
fn secret_log_error(error: &SecretError) -> SafeLogError {
    let field = match error {
        SecretError::Missing { field }
        | SecretError::Ambiguous { field }
        | SecretError::Unreadable { field, .. }
        | SecretError::Empty { field, .. } => field.as_str(),
    };
    let section = match field {
        "control_db.password" => Some(SchemaField::ControlDb),
        "journal_db.password" => Some(SchemaField::JournalDb),
        "clickhouse.password" => Some(SchemaField::Clickhouse),
        _ => None,
    };
    let code = match error {
        SecretError::Missing { .. } => match field {
            "control_db.password" => "control_db.password_file",
            "journal_db.password" => "journal_db.password_file",
            "clickhouse.password" => "clickhouse.password_file",
            _ => "missing_secret",
        },
        SecretError::Ambiguous { .. } => "ambiguous_secret",
        SecretError::Unreadable { .. } => "unreadable_secret",
        SecretError::Empty { .. } => "empty_secret",
    };
    let path = section.map(|field| {
        [
            SchemaSegment::Field(field),
            SchemaSegment::Field(SchemaField::PasswordFile),
        ]
    });
    SafeLogError::new(code, path.as_ref().map_or(&[], |path| path.as_slice()))
        .expect("static error schema")
}

fn bootstrap_diagnostic(service: &str, source: &'static str, code: &'static str) -> ExitCode {
    let safe = SafeLogError::new(code, &[]).expect("static diagnostic code");
    eprintln!("metrilark-{service}: {source}: {}", safe.as_str());
    ExitCode::from(EXIT_CONFIG)
}

fn configuration_diagnostic_codes(error: &ConfigError) -> Vec<&'static str> {
    // These are schema names, never arbitrary keys parsed from config input.
    const KEYS: &[&str] = &[
        "readiness.probe_timeout_ms",
        "log.format",
        "control_db.host",
        "control_db.port",
        "control_db.user",
        "control_db.database",
        "control_db.max_connections",
        "control_db.acquire_timeout_ms",
        "control_db.password",
        "journal_db.host",
        "journal_db.port",
        "journal_db.user",
        "journal_db.database",
        "journal_db.max_connections",
        "journal_db.acquire_timeout_ms",
        "journal_db.password",
        "journal_sampler_db.host",
        "journal_sampler_db.port",
        "journal_sampler_db.user",
        "journal_sampler_db.database",
        "journal_sampler_db.max_connections",
        "journal_sampler_db.acquire_timeout_ms",
        "journal_sampler_db.password",
        "journal_maint_db.host",
        "journal_maint_db.port",
        "journal_maint_db.user",
        "journal_maint_db.database",
        "journal_maint_db.max_connections",
        "journal_maint_db.acquire_timeout_ms",
        "journal_maint_db.password",
        "journal_maint_standby_db.host",
        "journal_maint_standby_db.port",
        "journal_maint_standby_db.user",
        "journal_maint_standby_db.database",
        "journal_maint_standby_db.max_connections",
        "journal_maint_standby_db.acquire_timeout_ms",
        "journal_maint_standby_db.password",
        "journal_worker_db.host",
        "journal_worker_db.port",
        "journal_worker_db.user",
        "journal_worker_db.database",
        "journal_worker_db.max_connections",
        "journal_worker_db.acquire_timeout_ms",
        "journal_worker_db.password",
        "journal_ledger_db.host",
        "journal_ledger_db.port",
        "journal_ledger_db.user",
        "journal_ledger_db.database",
        "journal_ledger_db.max_connections",
        "journal_ledger_db.acquire_timeout_ms",
        "journal_ledger_db.password",
        "ledger_db.host",
        "ledger_db.port",
        "ledger_db.user",
        "ledger_db.database",
        "ledger_db.max_connections",
        "ledger_db.acquire_timeout_ms",
        "ledger_db.password",
        "deletion_runner_db.host",
        "deletion_runner_db.port",
        "deletion_runner_db.user",
        "deletion_runner_db.database",
        "deletion_runner_db.max_connections",
        "deletion_runner_db.acquire_timeout_ms",
        "deletion_runner_db.password",
        "clickhouse.url",
        "clickhouse.user",
        "clickhouse.database",
        "clickhouse.password",
        "api.ops_listen_addr",
        "ingest.journal_epoch",
        "ingest.max_in_flight",
        "ingest.request_timeout_secs",
        "ingest.ops_listen_addr",
        "salt_rotator.ops_listen_addr",
        "billing.providers",
        "billing.fake.url",
        "billing.fake.page_url",
        "sentry.dsn",
        "sentry.release",
    ];
    match error {
        ConfigError::Load(_) => vec!["configuration_load_failed"],
        ConfigError::Invalid(messages) => messages
            .iter()
            .map(|message| {
                KEYS.iter()
                    .copied()
                    .find(|key| {
                        message
                            .strip_prefix(key)
                            .is_some_and(|tail| tail.starts_with(':'))
                    })
                    .unwrap_or("invalid_configuration")
            })
            .collect(),
    }
}

/// Loads and validates settings, refuses a test or fake-provider build where
/// it may not run, then installs logging.
///
/// Logging is not set up yet when configuration fails, so the error goes to
/// stderr as plain text. It names keys, never secret values.
fn bootstrap(
    name: &'static str,
    version: &'static str,
) -> Result<(Settings, Option<FlushOnDrop>), ExitCode> {
    metrilark_core::telemetry::install_panic_hook();
    let settings = Settings::load().map_err(|error| {
        for code in configuration_diagnostic_codes(&error) {
            bootstrap_diagnostic(name, "configuration", code);
        }
        ExitCode::from(EXIT_CONFIG)
    })?;
    metrilark_core::deploy::check_test_hooks(settings.env)
        .map_err(|error| bootstrap_diagnostic(name, "test-hooks", error.code()))?;
    // Before any pool or listener: a fake-provider build outside test and
    // staging-local, or without its signing key, never starts (4-04, D-1).
    settings
        .billing
        .check_fake_build(settings.env)
        .map_err(|error| bootstrap_diagnostic(name, "fake-providers", error.code()))?;
    let reporter = ErrorReporter::from_settings(&settings, name, version);
    let flush = reporter.clone().map(ErrorReporter::flush_on_drop);
    metrilark_core::telemetry::init_with_reporter(settings.log.format, reporter).map_err(
        |error| match error {
            TelemetryError::InvalidFilter(_) => {
                bootstrap_diagnostic(name, "RUST_LOG", "invalid_log_filter")
            }
            TelemetryError::Init(_) => {
                bootstrap_diagnostic(name, "logging", "log_subscriber_init_failed")
            }
        },
    )?;
    tracing::info!(service = name, version, "configuration loaded");
    metrilark_core::deploy::announce_build();
    Ok((settings, flush))
}

/// What one process serves.
pub struct Service {
    pub name: &'static str,
    pub public: Option<(SocketAddr, Router)>,
    pub ops_addr: SocketAddr,
    pub routes: Vec<&'static str>,
    pub jobs: Vec<Job>,
    pub post_drain_jobs: Vec<Job>,
    pub readiness: Readiness,
    /// `/metrics` on the ops listener; `None` serves no metrics.
    pub metrics: Option<PrometheusHandle>,
    pub drain_timeout: Duration,
    /// How long `/readyz` answers 503 before the listeners stop accepting.
    pub drain_notice: Duration,
    /// Join budget for post-drain jobs after listeners finish (or time out).
    pub post_drain_timeout: Duration,
}

impl std::fmt::Debug for Service {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Service")
            .field("name", &self.name)
            .field("routes", &self.routes)
            .field("jobs", &self.jobs.len())
            .field("post_drain_jobs", &self.post_drain_jobs.len())
            .finish_non_exhaustive()
    }
}

impl Service {
    /// Binds every listener, serves until `shutdown` fires, then gives
    /// in-flight requests `drain_timeout` to finish.
    pub async fn run(self, shutdown: Shutdown) -> std::io::Result<()> {
        let dropped =
            metrilark_core::telemetry::publish_startup_routes(self.routes.iter().copied())
                .map_err(|_| std::io::Error::other("route_catalogue_conflict"))?;
        crate::warn_dropped_routes(dropped);
        let ops = bind("ops", self.ops_addr).await?;
        let public = match self.public {
            Some((addr, router)) => Some((bind("public", addr).await?, router)),
            None => None,
        };
        let (cancel, cancelled) = tokio::sync::oneshot::channel::<()>();
        let external = shutdown;
        let shutdown = Shutdown::on(async move {
            tokio::select! { () = external.requested() => {}, _ = cancelled => {} }
        });
        // Fired only after listeners finish (or the run ends for any reason),
        // so post-drain jobs still see in-flight requests settle.
        let (post_drain, post_drain_rx) = tokio::sync::watch::channel(false);
        let mut jobs = tokio::task::JoinSet::new();
        for job in self.jobs {
            jobs.spawn(job(shutdown.clone()));
        }
        for job in self.post_drain_jobs {
            let mut stopping = post_drain_rx.clone();
            jobs.spawn(job(Shutdown::on(async move {
                let _ = stopping.wait_for(|stop| *stop).await;
            })));
        }
        if let Some(handle) = self.metrics.clone() {
            let stopping = shutdown.clone();
            jobs.spawn(async move {
                run_metrics_upkeep(handle, stopping).await;
                Ok(())
            });
        }
        let draining = Arc::new(AtomicBool::new(false));
        let ops_routes = ops_router_with_drain(self.readiness, self.metrics, draining.clone());
        // Listeners stop only after `/readyz` has said 503 for the notice.
        let listeners_stop = {
            let stopping = shutdown.clone();
            let notice = self.drain_notice;
            Shutdown::on(async move {
                stopping.requested().await;
                draining.store(true, Ordering::SeqCst);
                tokio::time::sleep(notice).await;
            })
        };
        let serving = async {
            match public {
                Some((listener, router)) => tokio::try_join!(
                    listener.serve(
                        with_request_tracing(with_http_metrics(router)),
                        listeners_stop.clone()
                    ),
                    ops.serve(ops_routes, listeners_stop.clone())
                )
                .map(|_| ()),
                None => ops.serve(ops_routes, listeners_stop.clone()).await,
            }
        };
        tokio::pin!(serving);
        let stop = tokio::select! {
            biased;
            () = shutdown.clone().requested() => Stop::Requested,
            result = &mut serving => Stop::Served(result),
            ended = jobs.join_next(), if !jobs.is_empty() => Stop::JobEnded(ended),
        };
        let result = match stop.or_requested(shutdown.is_requested()) {
            Stop::Requested => {
                let deadline = tokio::time::Instant::now() + self.drain_timeout;
                match tokio::time::timeout_at(deadline, &mut serving).await {
                    Ok(result) => result,
                    Err(_) => {
                        tracing::warn!(
                            timeout_ms =
                                u64::try_from(self.drain_timeout.as_millis()).unwrap_or(u64::MAX),
                            "drain timed out, closing open requests"
                        );
                        Ok(())
                    }
                }
            }
            Stop::Served(result) => result,
            Stop::JobEnded(_) => Err(std::io::Error::other("background_job_stopped")),
        };
        let _ = cancel.send(());
        let _ = post_drain.send(true);
        // Post-drain jobs (ingest outcome flush) get their own budget after
        // listeners finish: a full listener drain must not consume the time
        // the final report needs (3-06 review minor).
        let post_drain_deadline = tokio::time::Instant::now() + self.post_drain_timeout;
        if tokio::time::timeout_at(post_drain_deadline, async {
            while jobs.join_next().await.is_some() {}
        })
        .await
        .is_err()
        {
            // Encode the count in the existing closed-shape reason field.
            let reason = format!("jobs_remaining_{}", jobs.len());
            tracing::warn!(
                reason,
                timeout_ms = u64::try_from(self.post_drain_timeout.as_millis()).unwrap_or(u64::MAX),
                "background job drain timed out, aborting jobs"
            );
            jobs.abort_all();
            while jobs.join_next().await.is_some() {}
        }
        result?;
        tracing::info!(service = self.name, "shut down");
        Ok(())
    }
}

/// What ended the serving phase of [`Service::run`].
#[derive(Debug)]
enum Stop {
    Requested,
    Served(std::io::Result<()>),
    /// A job ended; carries how, so a failure is never taken for a stop.
    JobEnded(JobEnd),
}

/// How the first job to end did, as the join set reports it.
type JobEnd = Option<Result<Result<(), ()>, tokio::task::JoinError>>;

impl Stop {
    /// A job that ended cleanly once shutdown is requested is part of the
    /// stop, not a failure. On a multi-thread runtime the select can poll its
    /// shutdown branch just before the request and the jobs just after one
    /// ended on it: a SIGTERM right after start-up then exited with a failure.
    /// A job that returned an error or panicked stays a failure, requested or
    /// not: its exit status and log line must not depend on that timing.
    fn or_requested(self, requested: bool) -> Self {
        match self {
            Self::JobEnded(Some(Ok(Ok(())))) if requested => Self::Requested,
            other => other,
        }
    }
}

/// How often histogram samples are folded into their buckets. Without it a
/// process nobody scrapes would keep every raw sample in memory.
const METRICS_UPKEEP: Duration = Duration::from_secs(5);

async fn run_metrics_upkeep(handle: PrometheusHandle, shutdown: Shutdown) {
    let mut ticks = tokio::time::interval(METRICS_UPKEEP);
    let stopped = shutdown.requested();
    tokio::pin!(stopped);
    loop {
        tokio::select! {
            _ = ticks.tick() => handle.run_upkeep(),
            () = &mut stopped => return,
        }
    }
}

#[cfg(test)]
mod tests;

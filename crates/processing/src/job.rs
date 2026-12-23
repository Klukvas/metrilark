//! Processing job loop and readiness "cycle alive" probe (3-02 S5, Q2/Q7).

use crate::batch::{BatchProfile, InFlightGate};
use crate::journal::cycle::{CycleDeps, CycleError};
use crate::journal::restart_tracker::{SINGLE_ROW_ENTERED_COUNTER, SINGLE_ROW_MODE_GAUGE};
use crate::journal::{LeaderError, LeaderSession, RestartTracker, WatermarkRing, run_once};
use crate::registry::UNKNOWN_PROJECT_ROWS_COUNTER;
use crate::registry::{OrphanTracker, RegistryCache, RegistryError, sqlx_error_class};
use crate::resilience::{BREAKER_SINGLE_PROJECT_COUNTER, QUARANTINED_ROWS_COUNTER};
use crate::resilience::{ResilienceError, SafeguardState};
use crate::write::{AnalyticsWriteError, AnalyticsWriter, WriteStopAfter};
use chrono::Utc;
use clickhouse::Client;
use metrilark_core::health::{Probe, ProbeError, ProbeFuture};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tracing::{error, warn};

/// Unix time of the `processed_until` watermark after the last cycle. The
/// freshness SLO reads `time() - this`, so a stuck worker shows growing lag.
pub const PROCESSED_UNTIL_GAUGE: &str = "processing_processed_until_timestamp_seconds";

/// Unix time of the last registry snapshot this process held fresh
/// (`registry_snapshot_stale`: a snapshot older than 60 s).
pub const REGISTRY_SNAPSHOT_GAUGE: &str = "processing_registry_snapshot_timestamp_seconds";
/// 1 for the reason the worker stopped with, 0 for every other one; the label
/// set is [`StopReason::ALL`] and nothing else.
pub const STOP_REASON_GAUGE: &str = "processing_stop_reason";
/// Rows in `quarantine` as of the last successful state query.
pub const QUARANTINE_ROWS_GAUGE: &str = "processing_quarantine_rows";
/// Unix time of the oldest `accepted_at` in `quarantine`, 0 when it is empty.
pub const QUARANTINE_OLDEST_GAUGE: &str = "processing_quarantine_oldest_accepted_timestamp_seconds";

/// How long a stopping worker stays up after it set [`STOP_REASON_GAUGE`]:
/// two scrape intervals, so the series is seen before the process exits.
pub const STOP_REPORT_HOLD: Duration = Duration::from_secs(35);
/// One state query may not stall the cycle loop for longer than this.
pub const QUARANTINE_STATE_TIMEOUT: Duration = Duration::from_secs(10);
/// Pace of the quarantine state query: not every cycle.
pub const QUARANTINE_STATE_EVERY: Duration = Duration::from_secs(300);

const QUARANTINE_STATE: &str = include_str!("quarantine_state.ch.sql");

/// Why the job stopped; the `reason` label of [`STOP_REASON_GAUGE`]. Closed:
/// a new stopping error needs a variant here before it compiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    RegistrySeqRegress,
    /// The registry could not be read inside a cycle (not a regress).
    RegistryUnavailable,
    SystemInvariant,
    Safeguard,
    ClickhouseBisectUnlocalized,
}

impl StopReason {
    pub const ALL: [Self; 5] = [
        Self::RegistrySeqRegress,
        Self::RegistryUnavailable,
        Self::SystemInvariant,
        Self::Safeguard,
        Self::ClickhouseBisectUnlocalized,
    ];

    /// Equals [`cycle_error_class`] of the stopping error, except
    /// `registry_unavailable`, which folds the open set of database classes.
    pub const fn label(self) -> &'static str {
        match self {
            Self::RegistrySeqRegress => "registry_seq_regress",
            Self::RegistryUnavailable => "registry_unavailable",
            Self::SystemInvariant => "system_invariant",
            Self::Safeguard => "safeguard",
            Self::ClickhouseBisectUnlocalized => "clickhouse_bisect_unlocalized",
        }
    }

    /// The reason for an error that ends the job; `None` for the errors the
    /// loop retries.
    pub fn of(error: &CycleError) -> Option<Self> {
        match error {
            CycleError::Resilience(ResilienceError::BisectUnlocalized) => {
                Some(Self::ClickhouseBisectUnlocalized)
            }
            CycleError::Resilience(ResilienceError::Safeguard { .. }) => Some(Self::Safeguard),
            CycleError::Resilience(ResilienceError::SystemInvariant(_)) => {
                Some(Self::SystemInvariant)
            }
            CycleError::Registry(RegistryError::Regress { .. }) => Some(Self::RegistrySeqRegress),
            CycleError::Registry(RegistryError::Db(_) | RegistryError::Timeout) => {
                Some(Self::RegistryUnavailable)
            }
            _ => None,
        }
    }
}

/// Every reason at 0 so the series exists from a clean start.
fn publish_stop_reasons_clear() {
    for reason in StopReason::ALL {
        metrics::gauge!(STOP_REASON_GAUGE, "reason" => reason.label()).set(0.0);
    }
}

/// Every series that must exist from a clean start. Runs inside the job, which
/// the service spawns after it installed the metrics recorder; the builder
/// builds its own in `DayBuilder::start_series`.
fn publish_start_series() {
    publish_stop_reasons_clear();
    metrics::gauge!(SINGLE_ROW_MODE_GAUGE).set(0.0);
    zero_event_counters();
    // 0 until the first refresh: a worker that never reads the registry shows
    // as an old stamp, not as no series.
    metrics::gauge!(REGISTRY_SNAPSHOT_GAUGE).set(0.0);
}

/// Event counters exist at 0 from the start, so `increase()` sees their first
/// event. The rules keep a born branch for an event between a restart and the
/// first scrape.
fn zero_event_counters() {
    metrics::counter!(BREAKER_SINGLE_PROJECT_COUNTER).increment(0);
    metrics::counter!(UNKNOWN_PROJECT_ROWS_COUNTER).increment(0);
    metrics::counter!(QUARANTINED_ROWS_COUNTER).increment(0);
    metrics::counter!(SINGLE_ROW_ENTERED_COUNTER).increment(0);
}

/// Sets the reason, then waits `hold` doing nothing so a scrape can see it.
/// A shutdown signal ends the wait at once. The caller has already let go of
/// the journal session (see [`ProcessingJob::run`]).
async fn report_stop<S>(reason: StopReason, hold: Duration, shutdown: &mut S)
where
    S: std::future::Future<Output = ()> + Unpin,
{
    metrics::gauge!(STOP_REASON_GAUGE, "reason" => reason.label()).set(1.0);
    tokio::select! {
        biased;
        () = shutdown => {}
        () = tokio::time::sleep(hold) => {}
    }
}

/// A refused start (mapping_v newer than the worker, unclean ClickHouse, bad
/// checkpoint) is a version/state desync: the same `system_invariant` stop
/// as a runtime invariant, and the same hold before the process exits. Called
/// before the job has taken the leader session or any lock.
pub async fn report_startup_refusal<S>(hold: Duration, shutdown: &mut S)
where
    S: std::future::Future<Output = ()> + Unpin,
{
    publish_stop_reasons_clear();
    report_stop(StopReason::SystemInvariant, hold, shutdown).await;
}

/// Reports the stop reason of `error` (if it has one), then returns it.
async fn stop_with_report<S>(
    error: CycleError,
    hold: Duration,
    shutdown: &mut S,
) -> Result<(), CycleError>
where
    S: std::future::Future<Output = ()> + Unpin,
{
    if let Some(reason) = StopReason::of(&error) {
        report_stop(reason, hold, shutdown).await;
    }
    Err(error)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clickhouse::Row, serde::Deserialize)]
struct QuarantineState {
    n: u64,
    oldest_unix: i64,
}

async fn fetch_quarantine_state(
    client: &Client,
) -> Result<QuarantineState, clickhouse::error::Error> {
    client
        .query(QUARANTINE_STATE)
        .fetch_one::<QuarantineState>()
        .await
}

fn publish_quarantine_state(state: QuarantineState) {
    metrics::gauge!(QUARANTINE_ROWS_GAUGE).set(state.n as f64);
    // `min` over no rows is the epoch: 0 reads as "empty" in the rules.
    let oldest = if state.n == 0 {
        0
    } else {
        state.oldest_unix.max(0)
    };
    metrics::gauge!(QUARANTINE_OLDEST_GAUGE).set(oldest as f64);
}

/// One state query. A failure or a timeout keeps the last gauge values and logs.
async fn refresh_quarantine_state(client: &Client, limit: Duration) {
    let error_class = match tokio::time::timeout(limit, fetch_quarantine_state(client)).await {
        Ok(Ok(state)) => {
            publish_quarantine_state(state);
            return;
        }
        Ok(Err(error)) => {
            cycle_error_class(&CycleError::Write(AnalyticsWriteError::classify(error)))
        }
        Err(_) => "timeout",
    };
    warn!(
        target: "metrilark_processing::job",
        code = "quarantine_state_failed",
        error_class,
        "quarantine state query failed; gauges keep their last value"
    );
}

/// Shared liveness flag flipped after each successful cycle attempt.
#[derive(Debug, Default)]
pub struct CycleAlive {
    alive: AtomicBool,
    last_ok: std::sync::Mutex<Option<Instant>>,
}

impl CycleAlive {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn mark_ok(&self) {
        self.alive.store(true, Ordering::SeqCst);
        if let Ok(mut guard) = self.last_ok.lock() {
            *guard = Some(Instant::now());
        }
    }

    pub fn is_alive(&self, max_age: Duration) -> bool {
        if !self.alive.load(Ordering::SeqCst) {
            return false;
        }
        match self.last_ok.lock() {
            Ok(guard) => guard.is_some_and(|at| at.elapsed() <= max_age),
            Err(_) => false,
        }
    }
}

/// Readiness probe: processing cycle has completed successfully recently.
#[derive(Debug, Clone)]
pub struct CycleAliveProbe {
    alive: Arc<CycleAlive>,
    max_age: Duration,
}

impl CycleAliveProbe {
    pub fn new(alive: Arc<CycleAlive>, max_age: Duration) -> Self {
        Self { alive, max_age }
    }
}

impl Probe for CycleAliveProbe {
    fn name(&self) -> &'static str {
        "cycle_alive"
    }

    fn check(&self) -> ProbeFuture<'_> {
        Box::pin(async move {
            if self.alive.is_alive(self.max_age) {
                Ok(())
            } else {
                Err(ProbeError::new("processing cycle not alive"))
            }
        })
    }
}

/// Inputs for the processing loop (wired from the worker binary).
pub struct ProcessingJob {
    /// The process's leader session, shared with the day builder.
    pub leader: LeaderSession,
    pub writer: AnalyticsWriter,
    pub registry: RegistryCache,
    pub profile: BatchProfile,
    pub stream: String,
    pub alive: Arc<CycleAlive>,
    pub cycle_interval: Duration,
}

impl std::fmt::Debug for ProcessingJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessingJob")
            .field("profile", &self.profile)
            .field("stream", &self.stream)
            .field("cycle_interval", &self.cycle_interval)
            .finish_non_exhaustive()
    }
}

impl ProcessingJob {
    /// Run until `shutdown` resolves. No default-off flags (Q2).
    pub async fn run<F>(self, shutdown: F) -> Result<(), CycleError>
    where
        F: std::future::Future<Output = ()> + Send,
    {
        self.run_with_stop_hold(shutdown, STOP_REPORT_HOLD).await
    }

    /// [`ProcessingJob::run`] with the stop hold injected (zero in tests).
    ///
    /// At every stop below the journal turn is already gone: a stop error
    /// makes `leaves_session_unknown` true, so `turn.discard()` has ended the
    /// leader session (and its advisory lock) before the match, the in-flight
    /// permit went with `run_once`, and ClickHouse writes are single
    /// statements. The hold therefore holds nothing.
    pub(crate) async fn run_with_stop_hold<F>(
        mut self,
        shutdown: F,
        stop_hold: Duration,
    ) -> Result<(), CycleError>
    where
        F: std::future::Future<Output = ()> + Send,
    {
        tokio::pin!(shutdown);
        publish_start_series();
        let gate = InFlightGate::new(self.profile);
        let mut watermark = WatermarkRing::new();
        let mut last_checkpoint_at: Option<Instant> = None;
        let mut orphans = OrphanTracker::default();
        let mut safeguard = SafeguardState::default();
        // Lives as long as the process: only a new process counts as a restart.
        let mut restarts = RestartTracker::new();
        let mut interval = tokio::time::interval(self.cycle_interval);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut quarantine_tick = tokio::time::interval(QUARANTINE_STATE_EVERY);
        quarantine_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            tokio::select! {
                biased;
                () = &mut shutdown => return Ok(()),
                _ = quarantine_tick.tick() => {
                    refresh_quarantine_state(self.writer.client(), QUARANTINE_STATE_TIMEOUT).await;
                }
                _ = interval.tick() => {
                    match self.registry.refresh_if_stale().await {
                        // A snapshot is at most SNAPSHOT_MAX_AGE old here.
                        Ok(_) => metrics::gauge!(REGISTRY_SNAPSHOT_GAUGE)
                            .set(Utc::now().timestamp() as f64),
                        Err(error) => {
                            warn!(
                                target: "metrilark_processing::job",
                                code = "registry_snapshot_failed",
                                error_class = registry_error_class(&error),
                                "deletion registry snapshot failed; retrying"
                            );
                            continue;
                        }
                    }
                    let mut turn = match self.leader.turn().await {
                        Ok(turn) => turn,
                        Err(error) => {
                            warn!(
                                target: "metrilark_processing::job",
                                code = "journal_acquire_failed",
                                error_class = sqlx_error_class(&error),
                                "journal pool acquire failed"
                            );
                            continue;
                        }
                    };
                    let result = run_once(CycleDeps {
                        journal: turn.connection(),
                        writer: &self.writer,
                        profile: self.profile,
                        stream: &self.stream,
                        degraded: None,
                        registry: self.registry.current(),
                        orphans: Some(&mut orphans),
                        safeguard: Some(&mut safeguard),
                        watermark: &mut watermark,
                        last_checkpoint_at: &mut last_checkpoint_at,
                        gate: &gate,
                        stop_after: WriteStopAfter::Checkpoint,
                        restarts: &mut restarts,
                    }).await;
                    if result.as_ref().is_err_and(leaves_session_unknown) {
                        turn.discard();
                    } else {
                        drop(turn);
                    }
                    match result {
                        Ok(receipt) => {
                            self.alive.mark_ok();
                            metrics::gauge!(PROCESSED_UNTIL_GAUGE)
                                .set(receipt.processed_until.timestamp() as f64);
                            // One record per tick would take a full packet
                            // hours; inside a single-row range run back to back.
                            if receipt.single_row && receipt.advanced {
                                interval.reset_immediately();
                            }
                        }
                        Err(CycleError::TemporaryRetry) | Err(CycleError::Backpressure) => {
                            self.alive.mark_ok();
                        }
                        Err(error @ CycleError::Resilience(ResilienceError::BisectUnlocalized)) => {
                            error!(
                                target: "metrilark_processing::job",
                                code = "clickhouse_bisect_unlocalized",
                                "clickhouse bisect could not localize row"
                            );
                            return stop_with_report(error, stop_hold, &mut shutdown).await;
                        }
                        Err(error @ CycleError::Resilience(_))
                        | Err(error @ CycleError::Registry(_)) => {
                            warn!(
                                target: "metrilark_processing::job",
                                code = "processing_stop",
                                error_class = cycle_error_class(&error),
                                "processing stopped"
                            );
                            return stop_with_report(error, stop_hold, &mut shutdown).await;
                        }
                        Err(error) => {
                            warn!(
                                target: "metrilark_processing::job",
                                code = "processing_cycle_failed",
                                error_class = cycle_error_class(&error),
                                "processing cycle failed"
                            );
                        }
                    }
                }
            }
        }
    }
}

/// A failed cycle may leave a transaction or the lock in an unknown state,
/// so the session is ended. Backpressure and another process's lead never
/// changed it: a standby process keeps its session between attempts.
fn leaves_session_unknown(error: &CycleError) -> bool {
    !matches!(
        error,
        CycleError::Backpressure | CycleError::Leader(LeaderError::Contended)
    )
}

fn registry_error_class(error: &RegistryError) -> &'static str {
    match error {
        RegistryError::Db(class) => class,
        RegistryError::Timeout => "db_timeout",
        RegistryError::Regress { .. } => "registry_seq_regress",
    }
}

fn cycle_error_class(error: &CycleError) -> &'static str {
    match error {
        CycleError::TemporaryRetry => "temporary_retry",
        CycleError::Backpressure => "backpressure",
        CycleError::Resilience(ResilienceError::BisectUnlocalized) => {
            "clickhouse_bisect_unlocalized"
        }
        CycleError::Resilience(ResilienceError::Safeguard { .. }) => "safeguard",
        CycleError::Resilience(ResilienceError::SystemInvariant(_)) => "system_invariant",
        CycleError::Registry(error) => registry_error_class(error),
        CycleError::Write(error) if error.is_temporary() => "clickhouse_temporary",
        CycleError::Write(error) if error.is_deterministic() => "clickhouse_deterministic",
        CycleError::Write(_) => "clickhouse_write",
        CycleError::Leader(_) => "leader",
        CycleError::Read(_) => "journal_read",
        CycleError::Barrier(_) => "lsn_barrier",
        CycleError::Restart(_) => "worker_restart",
        CycleError::Cas(_) => "cas",
        CycleError::Durability(_) => "durability",
        CycleError::Checkpoint(_) => "checkpoint",
        CycleError::Mapping(_) => "mapping",
    }
}

/// Test recorder: what the emitters of this crate publish, per thread.
#[cfg(test)]
pub(crate) mod metric_capture {
    use metrics::{
        Counter, CounterFn, Gauge, GaugeFn, Histogram, Key, KeyName, Metadata, Recorder,
        SharedString, Unit,
    };
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    type Values = Arc<Mutex<BTreeMap<String, f64>>>;

    /// `name` or `name{label=value,..}`.
    fn full_name(key: &Key) -> String {
        let labels: Vec<String> = key
            .labels()
            .map(|label| format!("{}={}", label.key(), label.value()))
            .collect();
        if labels.is_empty() {
            key.name().to_owned()
        } else {
            format!("{}{{{}}}", key.name(), labels.join(","))
        }
    }

    struct Slot(Values, String);

    impl CounterFn for Slot {
        fn increment(&self, value: u64) {
            *self
                .0
                .lock()
                .expect("values")
                .entry(self.1.clone())
                .or_default() += value as f64;
        }
        fn absolute(&self, value: u64) {
            self.0
                .lock()
                .expect("values")
                .insert(self.1.clone(), value as f64);
        }
    }

    impl GaugeFn for Slot {
        fn increment(&self, value: f64) {
            *self
                .0
                .lock()
                .expect("values")
                .entry(self.1.clone())
                .or_default() += value;
        }
        fn decrement(&self, value: f64) {
            *self
                .0
                .lock()
                .expect("values")
                .entry(self.1.clone())
                .or_default() -= value;
        }
        fn set(&self, value: f64) {
            self.0.lock().expect("values").insert(self.1.clone(), value);
        }
    }

    #[derive(Default)]
    struct Capture(Values);

    impl Recorder for Capture {
        fn describe_counter(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
        fn describe_gauge(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
        fn describe_histogram(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
        fn register_counter(&self, key: &Key, _: &Metadata<'_>) -> Counter {
            Counter::from_arc(Arc::new(Slot(self.0.clone(), full_name(key))))
        }
        fn register_gauge(&self, key: &Key, _: &Metadata<'_>) -> Gauge {
            Gauge::from_arc(Arc::new(Slot(self.0.clone(), full_name(key))))
        }
        fn register_histogram(&self, _: &Key, _: &Metadata<'_>) -> Histogram {
            Histogram::noop()
        }
    }

    /// Values published while a closure (or an async test, via
    /// [`Captured::install`]) ran on this thread.
    pub(crate) struct Captured {
        recorder: Capture,
    }

    impl Captured {
        pub(crate) fn new() -> Self {
            Self {
                recorder: Capture::default(),
            }
        }

        pub(crate) fn run(f: impl FnOnce()) -> Self {
            let captured = Self::new();
            metrics::with_local_recorder(&captured.recorder, f);
            captured
        }

        /// For async tests on a current-thread runtime.
        pub(crate) fn install(&self) -> metrics::LocalRecorderGuard<'_> {
            metrics::set_default_local_recorder(&self.recorder)
        }

        /// `None` when the series was never touched.
        pub(crate) fn gauge(&self, name: &str) -> Option<f64> {
            self.recorder.0.lock().expect("values").get(name).copied()
        }

        pub(crate) fn counter(&self, name: &str) -> f64 {
            self.gauge(name).unwrap_or(0.0)
        }
    }
}

#[cfg(test)]
mod tests;

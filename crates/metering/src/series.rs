//! Prometheus series of the usage ledger (4-08): the metrics behind the
//! ledger alerts of `docs/operations/README.md`.
//!
//! Metric names are string literals in the macros so `scripts/ci/alert_metrics.py`
//! sees them; the label values are closed enums listed here, never an id of an
//! organisation, project or user. Gauges and counters are published at job
//! start (`init_*`) so a series exists before its first event; a gauge keeps
//! its last value when a read fails and is never set to 0 for a part that did
//! not run.

use std::sync::Mutex;

use chrono::{DateTime, Utc};

use crate::cp::CpError;
use crate::cycle::{CycleError, CycleOutcome};
use crate::types::Position;

/// Why the ledger job is stopped (`ledger_stopped{reason}`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    EpochMismatch,
    CursorMissing,
}

impl StopReason {
    const ALL: [Self; 2] = [Self::EpochMismatch, Self::CursorMissing];

    fn label(self) -> &'static str {
        match self {
            Self::EpochMismatch => "epoch_mismatch",
            Self::CursorMissing => "cursor_missing",
        }
    }
}

/// Side of a daily reconcile (`ledger_reconcile_breaches_total{side}`): the
/// hourly evidence of the journal, or ClickHouse plus quarantine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreachSide {
    Hourly,
    Ch,
}

impl BreachSide {
    const ALL: [Self; 2] = [Self::Hourly, Self::Ch];

    pub fn label(self) -> &'static str {
        match self {
            Self::Hourly => "hourly",
            Self::Ch => "ch",
        }
    }
}

/// A step whose failure is counted in `ledger_observe_failures_total{part}`:
/// the job logs and goes on, the counter keeps it from being silent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailedPart {
    ExpireCall,
    ExpireCheck,
    ExpireHorizon,
    ReconcilePass,
}

impl FailedPart {
    const ALL: [Self; 4] = [
        Self::ExpireCall,
        Self::ExpireCheck,
        Self::ExpireHorizon,
        Self::ReconcilePass,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::ExpireCall => "expire_call",
            Self::ExpireCheck => "expire_check",
            Self::ExpireHorizon => "expire_horizon",
            Self::ReconcilePass => "reconcile_pass",
        }
    }
}

fn timestamp(at: DateTime<Utc>) -> f64 {
    at.timestamp() as f64
}

/// Series of the accounting cycle, published when `LedgerJob::run` starts.
///
/// The stamp starts at the job's start time, not 0: the alert thresholds then
/// count from the start, and a worker that cannot complete its first cycle
/// does not read as "last success in 1970".
pub fn init_ledger(started_at: DateTime<Utc>) {
    metrics::gauge!("ledger_cycle_last_success_timestamp_seconds").set(timestamp(started_at));
    for reason in StopReason::ALL {
        metrics::gauge!("ledger_stopped", "reason" => reason.label()).set(0.0);
    }
    metrics::counter!("ledger_late_events_total").increment(0);
}

/// Series of the daily reconcile and the window-close backfill, published when
/// `ReconcileJob::run_loop` starts.
/// Unlike the other stamps, `ledger_reconcile_last_success_timestamp_seconds`
/// is deliberately NOT published here: it stays unset until a pass really runs
/// to the end, so a non-leader or a fresh install never looks like a success.
/// Its rule (`ledger_reconcile_failing`) is guarded by the failure counter, so
/// a fresh install without passes stays quiet.
pub fn init_reconcile() {
    for side in BreachSide::ALL {
        metrics::counter!("ledger_reconcile_breaches_total", "side" => side.label()).increment(0);
    }
    metrics::counter!("quota_window_close_missing_total").increment(0);
    init_failure_counters();
}

/// Series of the daily expire step, published when its task starts.
pub fn init_expire(started_at: DateTime<Utc>) {
    metrics::gauge!("ledger_expire_overdue").set(0.0);
    metrics::gauge!("ledger_expire_check_last_success_timestamp_seconds")
        .set(timestamp(started_at));
    init_failure_counters();
}

/// Idempotent: both tasks publish it, whichever starts first.
fn init_failure_counters() {
    for part in FailedPart::ALL {
        metrics::counter!("ledger_observe_failures_total", "part" => part.label()).increment(0);
    }
}

/// Remembers since when the ledger cursor C has been behind the journal J.
///
/// Lag definition: 0 while C equals J. Otherwise the age of the oldest event
/// the ledger has not applied, when the cycle has it in hand (the newest event
/// of the batch it just read is the closest known bound); when C differs from
/// J and nothing is readable (a gap), the time since C was first seen stuck at
/// its position. C advancing or catching up resets it. After a restart the
/// state is empty: a readable event gives its age, otherwise the lag counts
/// from the restart.
#[derive(Debug, Default)]
pub struct BehindTracker {
    behind: Option<(Option<Position>, DateTime<Utc>)>,
}

impl BehindTracker {
    /// Lag in seconds for one finished cycle: `position` is C after the cycle,
    /// `oldest_unapplied` the accepted_at of an unapplied event when known.
    pub fn observe(
        &mut self,
        caught_up: bool,
        position: Option<Position>,
        oldest_unapplied: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> f64 {
        if caught_up {
            self.behind = None;
            return 0.0;
        }
        let since = match (self.behind, oldest_unapplied) {
            (_, Some(oldest)) => oldest,
            (Some((seen, since)), None) if seen == position => since,
            _ => now,
        };
        self.behind = Some((position, since));
        (now - since).num_seconds().max(0) as f64
    }
}

// Relies on one `LedgerJob` per worker process (`job.rs`): a second job in the
// same process would share this state. `CyclePools` is built by struct literal
// in other crates, so the state cannot become a field without touching them.
static BEHIND: Mutex<BehindTracker> = Mutex::new(BehindTracker { behind: None });

/// Publishes `ledger_lag_seconds` for one finished cycle (see [`BehindTracker`]).
/// Returns the lag so the caller can log it.
pub fn observe_lag(
    caught_up: bool,
    position: Option<Position>,
    oldest_unapplied: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> f64 {
    let lag = BEHIND
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .observe(caught_up, position, oldest_unapplied, now);
    metrics::gauge!("ledger_lag_seconds").set(lag);
    lag
}

pub fn set_stopped(reason: StopReason, stopped: bool) {
    metrics::gauge!("ledger_stopped", "reason" => reason.label()).set(if stopped {
        1.0
    } else {
        0.0
    });
}

/// What one ledger cycle says about the job: a success stamps the cycle and
/// clears both stops; the two stop errors raise theirs; any other failure
/// leaves every series as it was (the stamp then ages).
pub fn cycle_finished(result: &Result<CycleOutcome, CycleError>, now: DateTime<Utc>) {
    match result {
        Ok(_) => {
            metrics::gauge!("ledger_cycle_last_success_timestamp_seconds").set(timestamp(now));
            for reason in StopReason::ALL {
                set_stopped(reason, false);
            }
        }
        // A foreign origin met while reading events reaches here without
        // `record_epoch_mismatch`, so the stop is set here as well.
        Err(CycleError::EpochMismatch) => set_stopped(StopReason::EpochMismatch, true),
        Err(CycleError::Cp(CpError::MissingCursor)) => set_stopped(StopReason::CursorMissing, true),
        Err(_) => {}
    }
}

/// A daily reconcile pass that ran to the end (not one that was skipped for
/// leadership or had no sealed hour to compare).
pub fn reconcile_pass_succeeded(now: DateTime<Utc>) {
    metrics::gauge!("ledger_reconcile_last_success_timestamp_seconds").set(timestamp(now));
}

pub fn count_late_event() {
    metrics::counter!("ledger_late_events_total").increment(1);
}

pub fn count_window_close_missing() {
    metrics::counter!("quota_window_close_missing_total").increment(1);
}

pub fn count_breaches(side: BreachSide, breaches: usize) {
    let breaches = u64::try_from(breaches).unwrap_or(u64::MAX);
    metrics::counter!("ledger_reconcile_breaches_total", "side" => side.label())
        .increment(breaches);
}

pub fn count_failure(part: FailedPart) {
    metrics::counter!("ledger_observe_failures_total", "part" => part.label()).increment(1);
}

/// Result of the overdue check of one expire step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverdueCheck {
    Overdue,
    Clear,
    Failed(FailedPart),
}

/// Publishes one expire step. `ledger_expire_overdue` follows only a check that
/// ran; the success stamp needs the call and the check both to have worked, so
/// a failing monthly call shows as an ageing stamp.
pub fn expire_step_finished(call_succeeded: bool, check: OverdueCheck, now: DateTime<Utc>) {
    if !call_succeeded {
        count_failure(FailedPart::ExpireCall);
    }
    match check {
        OverdueCheck::Overdue => metrics::gauge!("ledger_expire_overdue").set(1.0),
        OverdueCheck::Clear => metrics::gauge!("ledger_expire_overdue").set(0.0),
        OverdueCheck::Failed(part) => count_failure(part),
    }
    if call_succeeded && !matches!(check, OverdueCheck::Failed(_)) {
        metrics::gauge!("ledger_expire_check_last_success_timestamp_seconds").set(timestamp(now));
    }
}

#[cfg(test)]
pub(crate) mod recorder;
#[cfg(test)]
mod tests;

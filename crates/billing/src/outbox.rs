//! What the provider outbox sender decides (4-04 S11, ADR-0007 п. 6): which
//! queued calls go now, in what order, and what a call's result does to its
//! row. The calls themselves — `cancel_at_period_end` of a deletion request,
//! `resume` of its cancel, `cancel_now` of the 4-06 fence — are written by
//! the transactions that decide them and sent only after their COMMIT.
use crate::adapter::AdapterError;
use chrono::{DateTime, TimeDelta, Utc};
use std::collections::HashSet;
use std::time::Duration;
use uuid::Uuid;

/// How often every API process looks at the queue.
pub const OUTBOX_PERIOD: Duration = Duration::from_secs(30);
/// Calls one pass sends at most; the rest wait for the next pass.
pub const OUTBOX_BATCH: i64 = 100;
const FIRST_RETRY_SECONDS: i64 = 30;
const LAST_RETRY_SECONDS: i64 = 3600;

/// `provider_outbox.kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboxKind {
    CancelNow,
    CancelAtPeriodEnd,
    Resume,
}

impl OutboxKind {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "cancel_now" => Some(Self::CancelNow),
            "cancel_at_period_end" => Some(Self::CancelAtPeriodEnd),
            "resume" => Some(Self::Resume),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::CancelNow => "cancel_now",
            Self::CancelAtPeriodEnd => "cancel_at_period_end",
            Self::Resume => "resume",
        }
    }
}

/// `provider_outbox.state` of a row still waiting (`done` and `failed` are
/// never read back).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueState {
    Pending,
    /// Quarantined after a restore until reconciliation releases it (4-07).
    Held,
}

/// A waiting row as the sender reads it, oldest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueuedRow {
    pub id: Uuid,
    pub organization: Uuid,
    pub state: QueueState,
    pub next_attempt_at: DateTime<Utc>,
}

/// The rows to send now, in order. The calls of one organization go one
/// after another as they were written: a row that is held or waiting for
/// its retry holds every later row of its organization, so a `resume` never
/// overtakes the `cancel_at_period_end` it undoes.
pub fn sendable(rows: &[QueuedRow], now: DateTime<Utc>) -> Vec<QueuedRow> {
    let mut blocked = HashSet::new();
    let mut due = Vec::new();
    for row in rows {
        if blocked.contains(&row.organization) {
            continue;
        }
        if row.state == QueueState::Held || row.next_attempt_at > now {
            blocked.insert(row.organization);
            continue;
        }
        due.push(*row);
    }
    due
}

/// Why a call did not go through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallFailure {
    Adapter(AdapterError),
    /// No answer within `limits::PROVIDER_TIMEOUT`.
    Timeout,
    /// The row names a provider this build does not have.
    NotConfigured,
    /// The stored reference is not one a provider issues.
    BadReference,
}

/// What a call's result does to its row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Done,
    /// `attempts + 1`, `last_error_code`, the next try after [`retry_delay`].
    Retry {
        code: &'static str,
    },
    /// The provider answered no: repeating the call cannot change that, and
    /// the daily reconciliation brings the subscription in line.
    Failed {
        code: &'static str,
    },
}

pub fn outcome(result: Result<(), CallFailure>) -> Outcome {
    let failure = match result {
        Ok(()) => return Outcome::Done,
        Err(failure) => failure,
    };
    let code = match failure {
        CallFailure::Adapter(AdapterError::Refused) => return Outcome::Failed { code: "refused" },
        CallFailure::Adapter(AdapterError::Unavailable) => "unavailable",
        CallFailure::Adapter(AdapterError::InvalidResponse) => "invalid_response",
        CallFailure::Timeout => "timeout",
        CallFailure::NotConfigured => "not_configured",
        CallFailure::BadReference => "bad_reference",
    };
    Outcome::Retry { code }
}

/// The wait after the `attempts`-th failed try: 30 s, doubling, at most an
/// hour. A call is never given up for an unavailable provider; a queue that
/// does not drain is the 4-08 alert's to report.
pub fn retry_delay(attempts: i32) -> TimeDelta {
    let doublings = u32::try_from(attempts.saturating_sub(1))
        .unwrap_or(0)
        .min(16);
    let seconds = FIRST_RETRY_SECONDS
        .saturating_mul(1_i64 << doublings)
        .min(LAST_RETRY_SECONDS);
    TimeDelta::seconds(seconds)
}

#[cfg(test)]
mod tests;

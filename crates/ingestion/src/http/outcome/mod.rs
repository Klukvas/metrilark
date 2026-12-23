//! Ingest outcome for the diagnostics screen (decision 0-27, data model
//! «`ingest_outcome_hourly`, `ingest_last`, `ingest_outcome_flush`»).
//!
//! Only requests whose key or `pid` resolved to a project and environment are
//! counted; the unit is an event. Counters live in bounded memory and leave the
//! ACK path through [`OutcomeReporter`], which ticket 3-06 wires to the
//! `ingest_outcome_report(instance_id, rows)` SQL function. Metric labels are
//! closed lists only: never a project, environment or client input.
mod counters;
mod flush;
mod pg;
mod report;
mod tally;

pub use counters::{MAX_HOURLY_ROWS, MAX_LAST_ROWS, OutcomeCounters};
pub use flush::{
    FlushKind, Flushed, HOURLY_FLUSH_INTERVAL, LAST_FLUSH_INTERVAL, MAX_REPORT_ROWS,
    OutcomeReporter, REPORT_HORIZON, REPORT_TIMEOUT, SHUTDOWN_DRAIN, SHUTDOWN_RETRY_PAUSE,
    Undelivered, run,
};
pub use pg::PgOutcomeSink;
pub use report::{
    HourlyRow, InstanceId, InvalidInstanceId, LastRow, OutcomeReport, OutcomeSink, ReportError,
};
pub use tally::Tally;
pub(super) use tally::{Answered, Refused, count};

use crate::{SourceClass, journal::AuthorizedTenant};
use std::cmp::Ordering;
use uuid::Uuid;

/// Closed outcome list; mirrors the `CHECK` of `ingest_outcome_hourly.outcome`.
/// A new code needs a migration together with OpenAPI, never a new string here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Outcome {
    Accepted,
    InvalidPayload,
    PayloadTooLarge,
    InvalidOccurredAt,
    EventTooOld,
    HostnameNotAllowed,
    EventNameBlocked,
    DiagnosticTokenInvalid,
    QuotaExceeded,
    RateLimited,
    TemporarilyUnavailable,
}
impl Outcome {
    pub const ALL: [Self; 11] = [
        Self::Accepted,
        Self::InvalidPayload,
        Self::PayloadTooLarge,
        Self::InvalidOccurredAt,
        Self::EventTooOld,
        Self::HostnameNotAllowed,
        Self::EventNameBlocked,
        Self::DiagnosticTokenInvalid,
        Self::QuotaExceeded,
        Self::RateLimited,
        Self::TemporarilyUnavailable,
    ];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::InvalidPayload => "invalid_payload",
            Self::PayloadTooLarge => "payload_too_large",
            Self::InvalidOccurredAt => "invalid_occurred_at",
            Self::EventTooOld => "event_too_old",
            Self::HostnameNotAllowed => "hostname_not_allowed",
            Self::EventNameBlocked => "event_name_blocked",
            Self::DiagnosticTokenInvalid => "diagnostic_token_invalid",
            Self::QuotaExceeded => "quota_exceeded",
            Self::RateLimited => "rate_limited",
            Self::TemporarilyUnavailable => "temporarily_unavailable",
        }
    }
    /// The reject code of the closed list; `accepted` is never a rejection.
    pub fn rejection(code: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|outcome| *outcome != Self::Accepted && outcome.as_str() == code)
    }
    fn slot(self) -> usize {
        self as usize
    }
}
/// Text order, the order of the SQL `outcome` column the report is sorted by.
impl Ord for Outcome {
    fn cmp(&self, other: &Self) -> Ordering {
        self.as_str().cmp(other.as_str())
    }
}
impl PartialOrd for Outcome {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// `(project_id, environment_id, source_class)`: the `ingest_last` key and the
/// prefix of the `ingest_outcome_hourly` key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutcomeScope {
    pub project_id: Uuid,
    pub environment_id: Uuid,
    pub source_class: SourceClass,
}
impl OutcomeScope {
    pub fn of(tenant: &AuthorizedTenant) -> Self {
        Self {
            project_id: tenant.project_id,
            environment_id: tenant.environment_id,
            source_class: tenant.source_class,
        }
    }
    fn sort_key(&self) -> (Uuid, Uuid, &'static str) {
        (
            self.project_id,
            self.environment_id,
            self.source_class.as_str(),
        )
    }
}
/// Uuid byte order and `source_class` text order, as PostgreSQL sorts the key.
impl Ord for OutcomeScope {
    fn cmp(&self, other: &Self) -> Ordering {
        self.sort_key().cmp(&other.sort_key())
    }
}
impl PartialOrd for OutcomeScope {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

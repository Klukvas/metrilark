//! Typed consumer for `journal.quota_usage_hourly` (R5 foundation).

use chrono::{DateTime, Duration, Utc};
use thiserror::Error;
use uuid::Uuid;

/// Closed Unavailable reasons from metering.md / ready SQL provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnavailableReason {
    FoldedOnly,
    MissingBody,
    OutsideCoverage,
    UnknownOrigin,
    UnknownSourceHour,
    PendingOverlap,
    CutMismatch,
    InsufficientEvidence,
    Other,
}

impl UnavailableReason {
    pub fn parse(raw: &str) -> Self {
        match raw {
            "folded_only" => Self::FoldedOnly,
            "missing_body" => Self::MissingBody,
            "outside_coverage" => Self::OutsideCoverage,
            "unknown_origin" => Self::UnknownOrigin,
            "unknown_source_hour" => Self::UnknownSourceHour,
            "pending_overlap" => Self::PendingOverlap,
            "cut_mismatch" => Self::CutMismatch,
            "insufficient_evidence" => Self::InsufficientEvidence,
            _ => Self::Other,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrganizationScope {
    All,
    One(Uuid),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HourlyEvidenceRequest {
    pub operation_id: Uuid,
    pub dataset_id: Uuid,
    pub activation_id: Uuid,
    pub epoch: i32,
    pub from_hour: DateTime<Utc>,
    pub to_hour: DateTime<Utc>,
    pub organization_scope: OrganizationScope,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceCut {
    pub dataset_id: Uuid,
    pub activation_id: Uuid,
    pub epoch: i32,
    pub txid: Option<u64>,
    pub seq: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HourlyRow {
    pub organization_id: Uuid,
    pub project_id: Uuid,
    pub env_kind: String,
    pub source_class: String,
    pub hour_utc: DateTime<Utc>,
    pub billable: i64,
    pub diagnostic: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoveredEvidence {
    pub request: HourlyEvidenceRequest,
    pub source_cut: SourceCut,
    pub source_snapshot_id: String,
    pub rows: Vec<HourlyRow>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnavailableEvidence {
    pub request: HourlyEvidenceRequest,
    pub reason: UnavailableReason,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HourlyEvidence {
    Covered(CoveredEvidence),
    Unavailable(UnavailableEvidence),
}

#[derive(Debug, Error)]
pub enum HourlyError {
    #[error("quota_usage_hourly interval rejected (22P02)")]
    InvalidInterval,
    #[error("hourly sql: {0}")]
    Sql(#[from] sqlx::Error),
    #[error("unexpected hourly projection")]
    UnexpectedShape,
}

/// Detect hours where journal Covered counts disagree with an independent CP snapshot.
pub fn wrong_hours(
    journal: &[(DateTime<Utc>, i64)],
    control_plane: &[(DateTime<Utc>, i64)],
) -> Vec<DateTime<Utc>> {
    let mut wrong = Vec::new();
    for (hour, cp_units) in control_plane {
        let journal_units = journal
            .iter()
            .find(|(h, _)| h == hour)
            .map(|(_, u)| *u)
            .unwrap_or(0);
        if journal_units != *cp_units {
            wrong.push(*hour);
        }
    }
    wrong.sort_unstable();
    wrong
}

/// Coverage/reconcile operational re-alert cooldown (metering.md:617 «прежний»).
///
/// Shared with reconcile breach alerts. Distinct from anomaly-detector silence
/// until 7 days of genuine hourly history (metering.md:333–334 / §anomaly).
pub const HOURLY_UNAVAILABLE_COOLDOWN: Duration = Duration::minutes(15);

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn hour(h: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, 1, h, 0, 0).unwrap()
    }

    #[test]
    fn equal_total_wrong_hour_vectors_detect_both_hours() {
        // Journal truth 4k+0; CP candidates 2k+2k and 3k+1k share the window total.
        let journal = vec![(hour(10), 4000)];
        for control in [
            vec![(hour(10), 2000), (hour(11), 2000)],
            vec![(hour(10), 3000), (hour(11), 1000)],
        ] {
            assert_eq!(
                wrong_hours(&journal, &control),
                vec![hour(10), hour(11)],
                "{control:?}"
            );
            assert_eq!(
                journal.iter().map(|(_, u)| u).sum::<i64>(),
                control.iter().map(|(_, u)| u).sum::<i64>()
            );
        }
    }

    #[test]
    fn cut_behind_marks_missing_journal_hour_as_wrong() {
        let journal = vec![(hour(10), 100)];
        let control = vec![(hour(10), 100), (hour(11), 50)];
        assert_eq!(wrong_hours(&journal, &control), vec![hour(11)]);
    }
}

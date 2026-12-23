//! `previewPlanChange` (OpenAPI `PlanChangePreview`, ADR-0004 п. 2, 2а,
//! ADR-0008 пп. 1, 2): when a classified change takes effect, what it does to
//! the stop point and access, and the history depth before and after it.

use crate::dates::{RETENTION_GRACE, next_window_start};
use crate::plan_change::ChangeKind;
use chrono::{DateTime, Utc};

/// `RetentionPeriod.unit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeriodUnit {
    Day,
    Month,
}

impl PeriodUnit {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Day => "day",
            Self::Month => "month",
        }
    }
}

/// `RetentionTerms` (ADR-0008 п. 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetentionTerms {
    /// `paid` or `unpaid`.
    pub kind: &'static str,
    pub aggregates: (u32, PeriodUnit),
    pub raw: (u32, PeriodUnit),
}

/// Every paid tier keeps the same history.
pub const PAID_RETENTION: RetentionTerms = RetentionTerms {
    kind: "paid",
    aggregates: (25, PeriodUnit::Month),
    raw: (13, PeriodUnit::Month),
};
/// Trial and no subscription.
pub const UNPAID_RETENTION: RetentionTerms = RetentionTerms {
    kind: "unpaid",
    aggregates: (92, PeriodUnit::Day),
    raw: (92, PeriodUnit::Day),
};

/// A preview without its price; the price is the target plan's catalog row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preview {
    pub kind: ChangeKind,
    pub effective_at: DateTime<Utc>,
    /// `PlanChangePreview.consequences`, each once.
    pub consequences: &'static [&'static str],
    /// A change is only previewed from `active` or `past_due`: paid terms now.
    pub retention_current: RetentionTerms,
    pub retention_after: RetentionTerms,
    pub retention_changes_at: Option<DateTime<Utc>>,
}

/// The preview of `kind` at `now`. `period_end` is the provider's
/// `current_period_end`; `None` when a cancel has no period end to end at, or
/// the next window is past the last date chrono represents.
pub fn preview(
    kind: ChangeKind,
    now: DateTime<Utc>,
    period_end: Option<DateTime<Utc>>,
) -> Option<Preview> {
    let (effective_at, consequences): (_, &'static [&'static str]) = match kind {
        ChangeKind::Upgrade => (now, &["stop_point_raised_now"]),
        ChangeKind::Downgrade => (next_window_start(now)?, &["stop_point_lowered_next_window"]),
        ChangeKind::Cancel => (
            period_end?,
            &[
                "access_ends_at_period_end",
                "retention_reduced",
                "data_deleted_after_grace",
            ],
        ),
        ChangeKind::Resume | ChangeKind::CancelScheduledDowngrade => (now, &[]),
    };
    let (retention_after, retention_changes_at) = match kind {
        // Paid retention outlives the subscription by the grace (ADR-0008 п. 1).
        ChangeKind::Cancel => (UNPAID_RETENTION, Some(effective_at + RETENTION_GRACE)),
        _ => (PAID_RETENTION, None),
    };
    Some(Preview {
        kind,
        effective_at,
        consequences,
        retention_current: PAID_RETENTION,
        retention_after,
        retention_changes_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .expect("test timestamp")
            .with_timezone(&Utc)
    }

    /// The previews of docs/contracts/fixtures/dto/plan-change-preview.json.
    #[test]
    fn preview_matches_the_fixtures() {
        let now = at("2026-12-15T10:00:00Z");
        let period_end = Some(at("2027-01-05T00:00:00Z"));
        let rows = [
            (ChangeKind::Upgrade, now, PAID_RETENTION, None),
            (
                ChangeKind::Downgrade,
                at("2027-01-01T00:00:00Z"),
                PAID_RETENTION,
                None,
            ),
            (
                ChangeKind::Cancel,
                at("2027-01-05T00:00:00Z"),
                UNPAID_RETENTION,
                Some(at("2027-02-04T00:00:00Z")),
            ),
            (ChangeKind::Resume, now, PAID_RETENTION, None),
            (
                ChangeKind::CancelScheduledDowngrade,
                now,
                PAID_RETENTION,
                None,
            ),
        ];
        for (kind, effective_at, after, changes_at) in rows {
            let preview = preview(kind, now, period_end).expect("preview");
            assert_eq!(preview.effective_at, effective_at, "{kind:?}");
            assert_eq!(preview.retention_current, PAID_RETENTION, "{kind:?}");
            assert_eq!(preview.retention_after, after, "{kind:?}");
            assert_eq!(preview.retention_changes_at, changes_at, "{kind:?}");
        }
    }

    #[test]
    fn consequences_follow_the_kind() {
        let now = at("2026-12-15T10:00:00Z");
        let consequences = |kind| {
            preview(kind, now, Some(now))
                .expect("preview")
                .consequences
                .to_vec()
        };
        assert_eq!(consequences(ChangeKind::Upgrade), ["stop_point_raised_now"]);
        assert_eq!(
            consequences(ChangeKind::Downgrade),
            ["stop_point_lowered_next_window"]
        );
        assert_eq!(
            consequences(ChangeKind::Cancel),
            [
                "access_ends_at_period_end",
                "retention_reduced",
                "data_deleted_after_grace"
            ]
        );
        assert!(consequences(ChangeKind::Resume).is_empty());
        assert!(consequences(ChangeKind::CancelScheduledDowngrade).is_empty());
    }

    #[test]
    fn a_cancel_needs_the_period_end() {
        let now = at("2026-12-15T10:00:00Z");
        assert_eq!(preview(ChangeKind::Cancel, now, None), None);
        assert!(preview(ChangeKind::Upgrade, now, None).is_some());
    }
}

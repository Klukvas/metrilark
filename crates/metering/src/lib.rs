//! Usage counting, quotas and the usage ledger (ADR-0004, metering.md).
mod alerts;
mod anomaly;
pub mod archive;
mod cp;
#[cfg(feature = "test-hooks")]
pub mod crash;
mod cycle;
mod expire;
mod hourly;
mod job;
mod journal;
mod mint;
mod notice;
mod quota;
mod reconcile;
mod reconcile_job;
pub mod restore_capture;
pub mod restore_position;
mod series;
mod types;
mod upgrade_suggest;
pub mod usage_screen;
mod window_close;
mod window_consistency;
pub use alerts::AlertCooldownGate;
pub use anomaly::{AnomalyHour, AnomalyValue, QuotaAnomaly, quota_anomalies};
pub use cp::{CpError, StoredAdjustment, list_production_environment_ids};
pub use cycle::{CycleError, CycleOutcome, CyclePools};
pub use expire::{
    LEDGER_EXPIRE_CHECK, LEDGER_EXPIRE_OVERDUE_GRACE, LEDGER_RETENTION, aged_rows_present,
    call_ledger_expire, expire_overdue_threshold, run_expire_loop, run_expire_step,
};
pub use hourly::{
    CoveredEvidence, HOURLY_UNAVAILABLE_COOLDOWN, HourlyError, HourlyEvidence,
    HourlyEvidenceRequest, HourlyRow, OrganizationScope, SourceCut, UnavailableEvidence,
    UnavailableReason, wrong_hours,
};
pub use job::LedgerJob;
pub use journal::{
    LowerShape, accepted_at_lower_bound, fetch_hourly_evidence, fetch_hourly_evidence_with_gate,
    hourly_evidence_from_rows, lower_shape_for_cursor,
};
pub use mint::{
    OrdinarySealEvidence, ordinary_bound_supported, ordinary_until_for_processed,
    record_ordinary_seal,
};
pub use notice::{
    DueNotice, NoticeLetter, NoticeThreshold, NoticeWindow, STOP_REPEAT_HOURS, SentNotice,
    due_notices, notice_point,
};
pub use quota::{QuotaLimits, horizon_quota_stalled, quota_stopped, staging_limit};
pub use reconcile::{
    ExclusionSpan, HourCount, ReconcileBreach, ReconcileExclusion, ReconcileResult,
    absolute_threshold_breached, covered_to_hour_counts, exclusions_for_clickhouse, find_breaches,
    hour_excluded, reconcile_threshold, reconcile_with_clickhouse, reconcile_with_hourly_evidence,
    relative_threshold_breached, threshold_breached,
};
pub use reconcile_job::{RECONCILE_UTC_HOUR, ReconcileJob, ReconcileJobError, ReconcilePassCounts};
pub use restore_position::{
    ConsumerCursor, FrozenCutView, JournalPos, NormalizedCursor, RestoreOrigin,
    RestorePositionError, mirror_after_rebase, rebase_position, refuse_forced_advance_below_c,
    restore_floor_requires_processed_ancestry,
};
pub use types::{
    ACCEPTED_AT_PARTITION_GUARD, EVENT_BATCH_LIMIT, LAG_ALERT_THRESHOLD, LAG_PAGE_THRESHOLD,
    MIRROR_HISTORY, MIRROR_PURGE_LAG, RECONCILE_ABSOLUTE_EVENTS, RECONCILE_RELATIVE_PCT,
    bill_class_text, env_kind_text, is_billable_tariff, month_window_start, source_class_text,
};
pub use upgrade_suggest::{ClosedWindow, upgrade_suggest_window};
pub use window_close::{
    WINDOW_CLOSE_MISSING_ALERT, WindowAdjustment, WindowCloseError, WindowCloseInput,
    backfill_missing_window_closes, backfill_window_close_if_missing, build_window_close_input,
    insert_window_close, is_paid_plan, last_hour_of_window, missing_snapshot_alert_due,
    note_missing_if_due, seals_window_close, snapshot_closed_windows_after_seal, validate_snapshot,
    window_billable_units, window_end_exclusive,
};
pub use window_consistency::{
    NotApplicable, OriginIdentity, VerifiedSeed, WindowConsistency, WindowConsistencyError,
    accept_not_applicable, accept_verified_seed, verify_with_covered_hours,
};

/// Journal LOGIN for the ledger task (ADR-0001 §12). Activated in 3-03 S1;
/// never the writer `ingest_writer` / `journal_db` credentials.
pub const JOURNAL_LEDGER_ROLE: &str = "ledger_journal";

/// Per-hour, per-dimension BIGINT counts for the R7 restore-gap calculation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestoreGapCounts {
    /// Accepted billable source count; must be nonnegative.
    pub source_units: i64,
    /// Signed ledger + open + late + correction net, excluding credits.
    pub cp_net_units: i64,
    /// Accepted retained journal overlap; must be nonnegative.
    pub retained_overlap_units: i64,
}

/// Invalid accepted counts or an unrepresentable restore-gap correction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreGapError {
    /// The source accepted count is negative.
    NegativeSourceUnits,
    /// The retained journal accepted count is negative.
    NegativeRetainedOverlapUnits,
    /// Checked arithmetic failed or the final correction does not fit BIGINT.
    Overflow,
}

impl std::fmt::Display for RestoreGapError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::NegativeSourceUnits => "restore-gap source units must be nonnegative",
            Self::NegativeRetainedOverlapUnits => {
                "restore-gap retained overlap units must be nonnegative"
            }
            Self::Overflow => "restore-gap arithmetic exceeds its supported integer range",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for RestoreGapError {}

/// Computes `max(0, source_units - cp_net_units - retained_overlap_units)`.
///
/// The CP net keeps its sign. Subtraction uses checked wide arithmetic before
/// flooring the final expression and checking the result against BIGINT.
/// Zero means no correction is needed; only positive results may be inserted.
///
/// This pure helper does not validate restore proofs, hours, scope, or retries.
/// The caller must supply matching counts and zero overlap outside the first
/// retained journal hour, as required by `docs/contracts/metering.md` R7.
///
/// # Errors
///
/// Returns [`RestoreGapError::NegativeSourceUnits`] or
/// [`RestoreGapError::NegativeRetainedOverlapUnits`] for negative accepted
/// counts. Returns [`RestoreGapError::Overflow`] if checked arithmetic fails
/// or the final nonnegative correction exceeds `i64::MAX`.
pub fn restore_gap_correction(counts: RestoreGapCounts) -> Result<i64, RestoreGapError> {
    if counts.source_units < 0 {
        return Err(RestoreGapError::NegativeSourceUnits);
    }
    if counts.retained_overlap_units < 0 {
        return Err(RestoreGapError::NegativeRetainedOverlapUnits);
    }

    let correction = i128::from(counts.source_units)
        .checked_sub(i128::from(counts.cp_net_units))
        .and_then(|difference| difference.checked_sub(i128::from(counts.retained_overlap_units)))
        .ok_or(RestoreGapError::Overflow)?
        .max(0);

    i64::try_from(correction).map_err(|_| RestoreGapError::Overflow)
}

#[cfg(test)]
mod tests {
    use super::{JOURNAL_LEDGER_ROLE, RestoreGapCounts, RestoreGapError, restore_gap_correction};

    #[test]
    fn journal_ledger_role_is_exact_section_twelve_name() {
        assert_eq!(JOURNAL_LEDGER_ROLE, "ledger_journal");
        assert_ne!(JOURNAL_LEDGER_ROLE, "worker_reader");
        assert_ne!(JOURNAL_LEDGER_ROLE, "ingest_writer");
    }

    #[test]
    fn billable_tariff_helper_is_exported() {
        assert!(super::is_billable_tariff("production", "billable"));
        assert!(!super::is_billable_tariff("staging", "billable"));
    }

    fn correction(
        source_units: i64,
        cp_net_units: i64,
        overlap: i64,
    ) -> Result<i64, RestoreGapError> {
        restore_gap_correction(RestoreGapCounts {
            source_units,
            cp_net_units,
            retained_overlap_units: overlap,
        })
    }

    #[test]
    fn subtracts_cp_and_retained_overlap() {
        assert_eq!(correction(12, 3, 4), Ok(5));
        assert_eq!(correction(12, 3, 0), Ok(9));
    }

    #[test]
    fn preserves_negative_cp_net() {
        assert_eq!(correction(3, -1, 0), Ok(4));
        assert_eq!(correction(0, -1, 0), Ok(1));
        assert_eq!(correction(3, -4, 2), Ok(5));
    }

    #[test]
    fn floors_only_the_final_expression() {
        assert_eq!(correction(0, 0, 0), Ok(0));
        assert_eq!(correction(3, 3, 0), Ok(0));
        assert_eq!(correction(3, 4, 0), Ok(0));
        assert_eq!(correction(3, -1, 5), Ok(0));
        assert_eq!(correction(0, i64::MAX, i64::MAX), Ok(0));
    }

    #[test]
    fn rejects_negative_accepted_counts() {
        for negative in [-1, i64::MIN] {
            assert_eq!(
                correction(negative, 0, 0),
                Err(RestoreGapError::NegativeSourceUnits)
            );
            assert_eq!(
                correction(0, 0, negative),
                Err(RestoreGapError::NegativeRetainedOverlapUnits)
            );
        }
    }

    #[test]
    fn checks_bigint_range_after_wide_subtraction_and_overlap() {
        assert_eq!(correction(i64::MAX, 0, 0), Ok(i64::MAX));
        assert_eq!(correction(i64::MAX, -1, 1), Ok(i64::MAX));
        assert_eq!(correction(0, i64::MIN, 1), Ok(i64::MAX));
        assert_eq!(
            correction(i64::MAX, i64::MIN, i64::MAX),
            Err(RestoreGapError::Overflow)
        );
    }

    #[test]
    fn rejects_positive_correction_overflow_without_wrapping() {
        assert_eq!(correction(i64::MAX, -1, 0), Err(RestoreGapError::Overflow));
        assert_eq!(correction(0, i64::MIN, 0), Err(RestoreGapError::Overflow));
        assert_eq!(
            correction(i64::MAX, i64::MIN, 0),
            Err(RestoreGapError::Overflow)
        );
    }
}

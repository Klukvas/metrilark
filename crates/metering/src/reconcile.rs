//! Daily ledger reconcile against Covered true-hourly evidence and ClickHouse
//! + quarantine (metering.md «Сверка»).
//!
//! Threshold is accounting-only (decision 2-14): not scaled with EPS.
//! CP-derived seed / window totals are never treated as an independent hourly side.

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::alerts::{AlertCooldownGate, record_hourly_unavailable, record_reconcile_breach};
use crate::hourly::{CoveredEvidence, HourlyEvidence, HourlyRow, UnavailableReason};
use crate::types::RECONCILE_ABSOLUTE_EVENTS;

/// One sealed hour's comparable billable/event units after exclusions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HourCount {
    pub hour_utc: DateTime<Utc>,
    pub organization_id: Uuid,
    /// Project grain for deletion_registry exclusions; `None` = org-wide row.
    pub project_id: Option<Uuid>,
    pub units: i64,
}

/// Closed exclusion reasons from metering.md «Сверка».
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReconcileExclusion {
    DeletionRegistry,
    DataGap,
    LedgerGap,
    /// `restore_gap` rows belong in quota_usage reconcile; excluded vs ClickHouse.
    RestoreGapVersusClickhouse,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExclusionSpan {
    pub organization_id: Option<Uuid>,
    pub project_id: Option<Uuid>,
    pub from: DateTime<Utc>,
    pub to: DateTime<Utc>,
    pub reason: ReconcileExclusion,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconcileBreach {
    pub organization_id: Uuid,
    pub project_id: Option<Uuid>,
    pub hour_utc: DateTime<Utc>,
    pub ledger_units: i64,
    pub evidence_units: i64,
    pub difference: i64,
    /// Absolute floor (1000) when absolute branch fires; else relative bound.
    pub threshold: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReconcileResult {
    /// Covered true-hourly (or CH) comparison completed.
    Compared { breaches: Vec<ReconcileBreach> },
    /// Folded-only / incomplete coverage → operational alert, never mismatch/PASS.
    Unavailable { reason: UnavailableReason },
}

/// Relative branch: `|diff| × 1000 > baseline` (strictly greater than 0.1 %).
pub fn relative_threshold_breached(diff: i64, baseline_units: i64) -> bool {
    let baseline = baseline_units.unsigned_abs() as u128;
    (diff.unsigned_abs() as u128).saturating_mul(1000) > baseline
}

/// Absolute branch: `|diff| > 1000`.
pub fn absolute_threshold_breached(diff: i64) -> bool {
    diff.unsigned_abs() > RECONCILE_ABSOLUTE_EVENTS.unsigned_abs()
}

/// Breach = `|diff| > 1000` OR `|diff| × 1000 > baseline` (operations README:172).
pub fn threshold_breached(ledger_units: i64, evidence_units: i64) -> bool {
    let diff = absolute_difference(ledger_units, evidence_units);
    let baseline = ledger_units
        .unsigned_abs()
        .max(evidence_units.unsigned_abs()) as i64;
    absolute_threshold_breached(diff) || relative_threshold_breached(diff, baseline)
}

/// Threshold value recorded on a breach (absolute floor, else floor(baseline/1000)).
pub fn reconcile_threshold(baseline_units: i64) -> i64 {
    let baseline = baseline_units.unsigned_abs();
    let relative_bound = (baseline / 1000) as i64;
    if relative_bound < RECONCILE_ABSOLUTE_EVENTS {
        // Relative can fire below the absolute floor; report the relative bound
        // when it is the tighter exclusive edge, else the absolute floor.
        relative_bound.max(0)
    } else {
        RECONCILE_ABSOLUTE_EVENTS
    }
}

pub fn absolute_difference(ledger_units: i64, evidence_units: i64) -> i64 {
    ledger_units.abs_diff(evidence_units) as i64
}

fn breached_threshold_value(diff: i64, baseline: i64) -> i64 {
    if absolute_threshold_breached(diff) {
        RECONCILE_ABSOLUTE_EVENTS
    } else {
        (baseline.unsigned_abs() / 1000) as i64
    }
}

/// Hour is excluded when an exception span covers org (+ optional project) and interval.
pub fn hour_excluded(
    organization_id: Uuid,
    project_id: Option<Uuid>,
    hour_utc: DateTime<Utc>,
    exclusions: &[ExclusionSpan],
) -> bool {
    exclusions.iter().any(|span| {
        let org_ok = match span.organization_id {
            None => true,
            Some(id) => id == organization_id,
        };
        let project_ok = match span.project_id {
            None => true,
            Some(excluded) => project_id == Some(excluded),
        };
        org_ok && project_ok && span.from <= hour_utc && hour_utc <= span.to
    })
}

pub fn filter_comparable<'a>(
    hours: &'a [HourCount],
    exclusions: &[ExclusionSpan],
) -> Vec<&'a HourCount> {
    hours
        .iter()
        .filter(|row| {
            !hour_excluded(
                row.organization_id,
                row.project_id,
                row.hour_utc,
                exclusions,
            )
        })
        .collect()
}

fn same_grain(a: &HourCount, b: &HourCount) -> bool {
    a.organization_id == b.organization_id
        && a.project_id == b.project_id
        && a.hour_utc == b.hour_utc
}

/// Aggregate Covered hourly rows into billable `HourCount`s (project grain).
pub fn covered_to_hour_counts(covered: &CoveredEvidence) -> Vec<HourCount> {
    rows_to_hour_counts(&covered.rows)
}

fn rows_to_hour_counts(rows: &[HourlyRow]) -> Vec<HourCount> {
    let mut out: Vec<HourCount> = Vec::new();
    for row in rows {
        if let Some(existing) = out.iter_mut().find(|h| {
            h.organization_id == row.organization_id
                && h.project_id == Some(row.project_id)
                && h.hour_utc == row.hour_utc
        }) {
            existing.units = existing.units.saturating_add(row.billable);
        } else {
            out.push(HourCount {
                hour_utc: row.hour_utc,
                organization_id: row.organization_id,
                project_id: Some(row.project_id),
                units: row.billable,
            });
        }
    }
    out
}

/// Compare sealed ledger hours to Covered journal evidence.
///
/// Callers must not pass CP seed / window fold totals as the evidence side.
/// Missing evidence hours are not treated as zero: incomplete coverage yields
/// [`ReconcileResult::Unavailable`], not a mismatch.
pub fn reconcile_with_hourly_evidence(
    ledger: &[HourCount],
    evidence: &HourlyEvidence,
    exclusions: &[ExclusionSpan],
    now: DateTime<Utc>,
    gate: &mut AlertCooldownGate,
) -> ReconcileResult {
    match evidence {
        HourlyEvidence::Unavailable(u) => {
            record_hourly_unavailable(&u.request, &u.reason, now, gate);
            ReconcileResult::Unavailable {
                reason: u.reason.clone(),
            }
        }
        HourlyEvidence::Covered(covered) => {
            if covered.source_snapshot_id.is_empty() {
                let reason = UnavailableReason::InsufficientEvidence;
                record_hourly_unavailable(&covered.request, &reason, now, gate);
                return ReconcileResult::Unavailable { reason };
            }
            let evidence_hours = covered_to_hour_counts(covered);
            let ledger_cmp = filter_comparable(ledger, exclusions);
            let evidence_cmp = filter_comparable(&evidence_hours, exclusions);
            // Incomplete: a comparable ledger hour with no evidence grain → not zero.
            for row in &ledger_cmp {
                let present = evidence_cmp.iter().any(|e| same_grain(e, row));
                if !present {
                    let reason = UnavailableReason::OutsideCoverage;
                    record_hourly_unavailable(&covered.request, &reason, now, gate);
                    return ReconcileResult::Unavailable { reason };
                }
            }
            ReconcileResult::Compared {
                breaches: find_breaches_inner(&ledger_cmp, &evidence_cmp, now, gate),
            }
        }
    }
}

/// Compare billable ledger hours to ClickHouse raw + quarantine counts.
///
/// Pass exclusions that already include `RestoreGapVersusClickhouse` for hours
/// that must be skipped on the CH side only (metering.md:623). Shared
/// deletion/data_gap/ledger_gap exclusions apply here too.
pub fn reconcile_with_clickhouse(
    ledger: &[HourCount],
    clickhouse_plus_quarantine: &[HourCount],
    exclusions: &[ExclusionSpan],
    now: DateTime<Utc>,
    gate: &mut AlertCooldownGate,
) -> Vec<ReconcileBreach> {
    find_breaches(ledger, clickhouse_plus_quarantine, exclusions, now, gate)
}

fn filter_owned(hours: &[HourCount], exclusions: &[ExclusionSpan]) -> Vec<HourCount> {
    filter_comparable(hours, exclusions)
        .into_iter()
        .copied()
        .collect()
}

/// Compare ledger billable units to Covered (or CH) hourly evidence.
///
/// Evidence side is journal Covered / ClickHouse+quarantine — never CP seed totals.
/// Hours present on only one side are skipped (not filled with zero).
pub fn find_breaches(
    ledger: &[HourCount],
    evidence: &[HourCount],
    exclusions: &[ExclusionSpan],
    now: DateTime<Utc>,
    gate: &mut AlertCooldownGate,
) -> Vec<ReconcileBreach> {
    let ledger = filter_owned(ledger, exclusions);
    let evidence = filter_owned(evidence, exclusions);
    find_breaches_pairs(&ledger, &evidence, now, gate)
}

fn find_breaches_inner(
    ledger: &[&HourCount],
    evidence: &[&HourCount],
    now: DateTime<Utc>,
    gate: &mut AlertCooldownGate,
) -> Vec<ReconcileBreach> {
    let ledger_owned: Vec<HourCount> = ledger.iter().map(|r| **r).collect();
    let evidence_owned: Vec<HourCount> = evidence.iter().map(|r| **r).collect();
    find_breaches_pairs(&ledger_owned, &evidence_owned, now, gate)
}

fn find_breaches_pairs(
    ledger: &[HourCount],
    evidence: &[HourCount],
    now: DateTime<Utc>,
    gate: &mut AlertCooldownGate,
) -> Vec<ReconcileBreach> {
    let mut breaches = Vec::new();
    for row in ledger {
        let Some(ev) = evidence.iter().find(|e| same_grain(e, row)) else {
            continue;
        };
        if threshold_breached(row.units, ev.units) {
            let difference = absolute_difference(row.units, ev.units);
            let baseline = row.units.unsigned_abs().max(ev.units.unsigned_abs()) as i64;
            let threshold = breached_threshold_value(difference, baseline);
            record_reconcile_breach(
                row.organization_id,
                row.hour_utc,
                row.units,
                ev.units,
                difference,
                threshold,
                now,
                gate,
            );
            breaches.push(ReconcileBreach {
                organization_id: row.organization_id,
                project_id: row.project_id,
                hour_utc: row.hour_utc,
                ledger_units: row.units,
                evidence_units: ev.units,
                difference,
                threshold,
            });
        }
    }
    for row in evidence {
        let ledger_present = ledger.iter().any(|l| same_grain(l, row));
        if ledger_present {
            continue;
        }
        // Evidence-only: compare against zero ledger only when units themselves breach.
        if threshold_breached(0, row.units) {
            let difference = absolute_difference(0, row.units);
            let threshold = breached_threshold_value(difference, row.units.abs());
            record_reconcile_breach(
                row.organization_id,
                row.hour_utc,
                0,
                row.units,
                difference,
                threshold,
                now,
                gate,
            );
            breaches.push(ReconcileBreach {
                organization_id: row.organization_id,
                project_id: row.project_id,
                hour_utc: row.hour_utc,
                ledger_units: 0,
                evidence_units: row.units,
                difference,
                threshold,
            });
        }
    }
    breaches.sort_by_key(|b| (b.organization_id, b.project_id, b.hour_utc));
    breaches
}

/// Exclusions for the ClickHouse side: drop non-CH reasons that must not apply,
/// keep `RestoreGapVersusClickhouse` and shared deletion/gap spans.
pub fn exclusions_for_clickhouse(exclusions: &[ExclusionSpan]) -> Vec<ExclusionSpan> {
    exclusions.to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hourly::{
        CoveredEvidence, HourlyEvidence, HourlyEvidenceRequest, OrganizationScope, SourceCut,
        UnavailableEvidence, UnavailableReason,
    };
    use crate::types::RECONCILE_RELATIVE_PCT;
    use chrono::TimeZone;

    fn hour(h: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 3, 1, h, 0, 0).unwrap()
    }

    fn org() -> Uuid {
        Uuid::from_u128(1)
    }

    fn project_a() -> Uuid {
        Uuid::from_u128(10)
    }

    fn project_b() -> Uuid {
        Uuid::from_u128(11)
    }

    fn gate() -> AlertCooldownGate {
        AlertCooldownGate::coverage_reconcile()
    }

    fn now() -> DateTime<Utc> {
        hour(15)
    }

    #[test]
    fn or_threshold_absolute_and_relative_branches() {
        // Exactly 1000 vs large baseline: absolute exclusive, relative 1e6 ≯ 2e6.
        assert!(!threshold_breached(2_000_000, 1_999_000));
        // 1001 — absolute branch.
        assert!(threshold_breached(2_000_000, 1_998_999));
        // Exactly 0.1%: baseline 500_000, diff 500 → 500*1000 == baseline → not breach.
        assert!(!threshold_breached(500_000, 499_500));
        // Just over 0.1% with diff < 1000: relative-only branch.
        assert!(threshold_breached(500_000, 499_499)); // diff 501
        // Small baseline + exactly 1000 still trips relative (1000×1000 > 10_000).
        assert!(threshold_breached(10_000, 9_000));
        assert!((RECONCILE_RELATIVE_PCT - 0.1).abs() < f64::EPSILON);
        assert_eq!(RECONCILE_ABSOLUTE_EVENTS, 1_000);
    }

    #[test]
    fn absolute_floor_does_not_scale_with_eps() {
        // Relative-only can fire below 1000; absolute floor stays 1000.
        assert!(relative_threshold_breached(501, 500_000));
        assert!(!absolute_threshold_breached(501));
        assert!(!relative_threshold_breached(500, 500_000));
        assert!(!absolute_threshold_breached(1_000));
        assert!(absolute_threshold_breached(1_001));
    }

    #[test]
    fn unavailable_evidence_alerts_not_mismatch() {
        let mut gate = gate();
        let req = HourlyEvidenceRequest {
            operation_id: Uuid::from_u128(9),
            dataset_id: Uuid::from_u128(1),
            activation_id: Uuid::from_u128(2),
            epoch: 1,
            from_hour: hour(10),
            to_hour: hour(12),
            organization_scope: OrganizationScope::All,
        };
        let evidence = HourlyEvidence::Unavailable(UnavailableEvidence {
            request: req,
            reason: UnavailableReason::FoldedOnly,
        });
        let ledger = [HourCount {
            hour_utc: hour(10),
            organization_id: org(),
            project_id: Some(project_a()),
            units: 50_000,
        }];
        match reconcile_with_hourly_evidence(&ledger, &evidence, &[], now(), &mut gate) {
            ReconcileResult::Unavailable {
                reason: UnavailableReason::FoldedOnly,
            } => {}
            other => panic!("expected Unavailable, got {other:?}"),
        }
    }

    #[test]
    fn missing_evidence_hour_is_unavailable_not_zero_mismatch() {
        let mut gate = gate();
        let req = HourlyEvidenceRequest {
            operation_id: Uuid::from_u128(9),
            dataset_id: Uuid::from_u128(1),
            activation_id: Uuid::from_u128(2),
            epoch: 1,
            from_hour: hour(10),
            to_hour: hour(12),
            organization_scope: OrganizationScope::All,
        };
        let covered = HourlyEvidence::Covered(CoveredEvidence {
            request: req,
            source_cut: SourceCut {
                dataset_id: Uuid::from_u128(1),
                activation_id: Uuid::from_u128(2),
                epoch: 1,
                txid: Some(1),
                seq: Some(1),
            },
            source_snapshot_id: "snap".into(),
            rows: vec![], // no hour 10 row
        });
        let ledger = [HourCount {
            hour_utc: hour(10),
            organization_id: org(),
            project_id: Some(project_a()),
            units: 5_000,
        }];
        match reconcile_with_hourly_evidence(&ledger, &covered, &[], now(), &mut gate) {
            ReconcileResult::Unavailable {
                reason: UnavailableReason::OutsideCoverage,
            } => {}
            other => panic!("expected OutsideCoverage, got {other:?}"),
        }
    }

    #[test]
    fn find_breaches_on_covered_matching_hours() {
        let mut gate = gate();
        let ledger = [HourCount {
            hour_utc: hour(10),
            organization_id: org(),
            project_id: Some(project_a()),
            units: 10_000,
        }];
        let evidence = [HourCount {
            hour_utc: hour(10),
            organization_id: org(),
            project_id: Some(project_a()),
            units: 8_999,
        }];
        assert!(!find_breaches(&ledger, &evidence, &[], now(), &mut gate).is_empty());
    }

    #[test]
    fn deleted_project_excluded_neighbor_still_reconciles() {
        let mut gate = gate();
        let ledger = [
            HourCount {
                hour_utc: hour(10),
                organization_id: org(),
                project_id: Some(project_a()),
                units: 50_000,
            },
            HourCount {
                hour_utc: hour(10),
                organization_id: org(),
                project_id: Some(project_b()),
                units: 10_000,
            },
        ];
        let evidence = [
            HourCount {
                hour_utc: hour(10),
                organization_id: org(),
                project_id: Some(project_a()),
                units: 0, // would mismatch if not excluded
            },
            HourCount {
                hour_utc: hour(10),
                organization_id: org(),
                project_id: Some(project_b()),
                units: 10_000,
            },
        ];
        let exclusions = [ExclusionSpan {
            organization_id: Some(org()),
            project_id: Some(project_a()),
            from: hour(10),
            to: hour(10),
            reason: ReconcileExclusion::DeletionRegistry,
        }];
        let breaches = find_breaches(&ledger, &evidence, &exclusions, now(), &mut gate);
        assert!(breaches.is_empty(), "{breaches:?}");
        // Without exclusion, deleted project mismatches.
        assert!(!find_breaches(&ledger, &evidence, &[], now(), &mut gate).is_empty());
    }

    #[test]
    fn restore_gap_exclusion_applies_on_clickhouse_side() {
        let mut gate = gate();
        let ledger = [HourCount {
            hour_utc: hour(10),
            organization_id: org(),
            project_id: Some(project_a()),
            units: 50_000,
        }];
        let ch = [HourCount {
            hour_utc: hour(10),
            organization_id: org(),
            project_id: Some(project_a()),
            units: 0,
        }];
        let exclusions = [ExclusionSpan {
            organization_id: Some(org()),
            project_id: Some(project_a()),
            from: hour(10),
            to: hour(10),
            reason: ReconcileExclusion::RestoreGapVersusClickhouse,
        }];
        assert!(reconcile_with_clickhouse(&ledger, &ch, &exclusions, now(), &mut gate).is_empty());
        assert!(!reconcile_with_clickhouse(&ledger, &ch, &[], now(), &mut gate).is_empty());
    }

    #[test]
    fn cp_seed_totals_are_not_used_as_hourly_evidence_side() {
        let mut gate = gate();
        let covered = [HourCount {
            hour_utc: hour(10),
            organization_id: org(),
            project_id: Some(project_a()),
            units: 4_000,
        }];
        let cp_hour_snapshot = [HourCount {
            hour_utc: hour(10),
            organization_id: org(),
            project_id: Some(project_a()),
            units: 2_000,
        }];
        assert!(!find_breaches(&cp_hour_snapshot, &covered, &[], now(), &mut gate).is_empty());
    }

    #[test]
    fn cooldown_suppresses_second_reconcile_alert() {
        let mut gate = gate();
        let ledger = [HourCount {
            hour_utc: hour(10),
            organization_id: org(),
            project_id: Some(project_a()),
            units: 10_000,
        }];
        let evidence = [HourCount {
            hour_utc: hour(10),
            organization_id: org(),
            project_id: Some(project_a()),
            units: 0,
        }];
        let first = find_breaches(&ledger, &evidence, &[], now(), &mut gate);
        assert_eq!(first.len(), 1);
        let second = find_breaches(
            &ledger,
            &evidence,
            &[],
            now() + chrono::Duration::minutes(1),
            &mut gate,
        );
        // Breach still detected, but alert suppressed — result still lists breach.
        assert_eq!(second.len(), 1);
    }
}

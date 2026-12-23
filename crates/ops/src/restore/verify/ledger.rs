//! Restore verify 7 (ADR-0008 §14). The worker's pinned seed_verification
//! stream supplies CP counts and its exact ledger cursor in one read-only
//! transaction. Never run this with a daily window sum or an ad hoc query
//! from the operator host. Archive and analytics are independent reads.
use super::Outcome;
use crate::restore::core::adjudication::Position;
use crate::restore::core::hourly_evidence::HeldSource;
use crate::restore::core::ordinary::ConsumerActuals;
use crate::restore::cp_restore::ledger::archive_load::VerifiedDay;
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_metering::{
    ExclusionSpan, HourCount, HourlyEvidenceRequest, OriginIdentity, WindowConsistency,
    threshold_breached,
};
use metrilark_storage::clickhouse::AnalyticsHttp;
use metrilark_storage::ledger_archive::S3LedgerArchive;
use metrilark_storage::reconcile_ch::fetch_billable_hourly;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

mod archive;
mod archive_manifest;
pub use archive_manifest::archive_digests;
mod binding;
pub use binding::{WorkerSection, scope_digest, segment_digest};
mod hourly;
mod observation;
pub mod replay_window;
pub use observation::LiveObservation;
#[cfg(test)]
mod tests;
pub mod transport;

/// The receipt produced independently for each section of seed_verification.
/// The source digest is S17's digest of the held segments, the CP digest
/// identifies the worker's immutable snapshot. The actor authenticates both.
#[derive(Debug)]
pub struct Receipt {
    pub request: HourlyEvidenceRequest,
    pub cut: Option<Position>,
    pub digest: [u8; 32],
}

/// All inputs come from the same verified operation. Missing sections are
/// unavailable, including an unproven empty archive or organization list.
#[derive(Debug)]
pub struct LedgerSnapshot {
    /// Pin from the separately authenticated inventory and window status.
    pub scope_pin: [u8; 32],
    pub request: HourlyEvidenceRequest,
    /// Lower bound the CP cursor has to have reached before verification.
    pub required_cut: Option<Position>,
    pub source: HeldSource,
    pub source_receipt: Receipt,
    pub cp: ConsumerActuals,
    pub cp_receipt: Receipt,
    pub active: OriginIdentity,
    pub window: WindowConsistency,
    /// Inclusive UTC day range of the archive inventory, independent of
    /// the keys the bucket currently exposes. Compare whole sealed days.
    pub archive_from: NaiveDate,
    pub archive_through: NaiveDate,
    /// Populate with [`archive_digests`]. The live reader rechecks each pin
    /// independently so a replacement pair cannot prove itself.
    pub archive_digests: BTreeMap<NaiveDate, [u8; 32]>,
    pub sealed_usage: Vec<Value>,
    /// Complete CP inventory, including organizations with zero usage.
    pub organizations: BTreeSet<Uuid>,
    pub production_environments: Vec<Uuid>,
    /// As in daily reconcile, both ends are inclusive hour starts. Only
    /// the analytics comparison excludes restore_gap.
    pub exclusions: Vec<ExclusionSpan>,
}

#[derive(Debug)]
pub struct LedgerEvidence<'a> {
    pub snapshot: &'a LedgerSnapshot,
    pub archive: &'a [VerifiedDay],
    pub clickhouse: &'a [HourCount],
}

type Key = (Uuid, Uuid, DateTime<Utc>);
type Counts = BTreeMap<Key, i64>;

fn unavailable(code: &'static str) -> Outcome {
    Outcome::Unavailable { code }
}

fn failed(code: &'static str, details: Value) -> Outcome {
    Outcome::Failed { code, details }
}

/// The worker's CH reader includes quarantine. A failed read is never an
/// empty result. The inventory includes organizations absent from CP counts
/// so a CH-only hour cannot disappear by iterating the CP rows alone.
pub async fn run_ledger(
    store: &S3LedgerArchive,
    worker: &AnalyticsHttp,
    snapshot: &LedgerSnapshot,
) -> Outcome {
    let control = match hourly::control(snapshot) {
        Ok(control) => control,
        Err(outcome) => return outcome,
    };
    let archive = match archive::read(store, snapshot).await {
        Ok(days) => days,
        Err(outcome) => return outcome,
    };
    let mut clickhouse = Vec::new();
    for organization in &snapshot.organizations {
        let rows = fetch_billable_hourly(
            worker,
            *organization,
            snapshot.request.from_hour,
            snapshot.request.to_hour,
            &snapshot.production_environments,
        )
        .await;
        match rows {
            Ok(rows) => clickhouse.extend(rows),
            Err(_) => return unavailable("ledger_clickhouse_read"),
        }
    }
    compare(
        &LedgerEvidence {
            snapshot,
            archive: &archive,
            clickhouse: &clickhouse,
        },
        &control,
    )
}

/// Pure counterpart of the reader, over verified archive objects.
pub fn ledger(evidence: &LedgerEvidence<'_>) -> Outcome {
    match hourly::control(evidence.snapshot) {
        Ok(control) => compare(evidence, &control),
        Err(outcome) => outcome,
    }
}

fn compare(evidence: &LedgerEvidence<'_>, control: &Counts) -> Outcome {
    let snapshot = evidence.snapshot;
    if let Err(outcome) = archive::compare(snapshot, evidence.archive) {
        return outcome;
    }
    let mut analytics = Counts::new();
    for row in evidence.clickhouse {
        let Some(project) = row.project_id else {
            return unavailable("ledger_clickhouse_scope");
        };
        let key = (row.organization_id, project, row.hour_utc);
        // The reader folds with saturation. Its upper sentinel cannot
        // distinguish an exact count from overflow.
        if !(0..i64::MAX).contains(&row.units)
            || !hourly::in_scope(snapshot, key)
            || analytics.insert(key, row.units).is_some()
        {
            return unavailable("ledger_clickhouse_counts");
        }
    }
    let keys: BTreeSet<_> = control.keys().chain(analytics.keys()).copied().collect();
    let mut checked = 0;
    let mut mismatches = 0;
    for key in keys {
        if hourly::excluded(snapshot, key, true) {
            continue;
        }
        checked += 1;
        let cp = control.get(&key).copied().unwrap_or_default();
        let ch = analytics.get(&key).copied().unwrap_or_default();
        if cp.abs_diff(ch) > i64::MAX as u64 || threshold_breached(cp, ch) {
            mismatches += 1;
        }
    }
    let details = json!({
        "from": snapshot.request.from_hour, "to": snapshot.request.to_hour,
        "archive_days": evidence.archive.len(), "sealed_rows": snapshot.sealed_usage.len(),
        "analytics_checked": checked, "analytics_mismatches": mismatches,
    });
    if mismatches > 0 {
        failed("ledger_clickhouse_mismatch", details)
    } else {
        Outcome::Passed(details)
    }
}

//! R5 and R6 are independent requirements. Every hour in the restored range
//! needs source coverage, even when the ledger has no row for that hour.
use super::{Counts, Key, LedgerSnapshot, Outcome, failed, unavailable};
use crate::restore::core::adjudication::Position;
use crate::restore::core::hourly_evidence::{Verify15, replay_evidence, verify15};
use crate::restore::core::ordinary::ActualsKind;
use crate::restore::cp_restore::ledger::gap::GapKey;
use crate::restore::cp_restore::ledger::hex;
use chrono::Duration;
use metrilark_metering::{
    HourCount, HourlyEvidence, HourlyEvidenceRequest, OrganizationScope, OriginIdentity,
    ReconcileExclusion, WindowConsistency, hour_excluded,
};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

pub(super) use crate::restore::core::aligned_hour as aligned;

pub(super) fn in_scope(snapshot: &LedgerSnapshot, (org, project, hour): Key) -> bool {
    !org.is_nil()
        && !project.is_nil()
        && snapshot.organizations.contains(&org)
        && aligned(hour)
        && snapshot.request.from_hour <= hour
        && hour < snapshot.request.to_hour
}

pub(super) fn excluded(
    snapshot: &LedgerSnapshot,
    (org, project, hour): Key,
    analytics: bool,
) -> bool {
    snapshot.exclusions.iter().any(|span| {
        (analytics || span.reason != ReconcileExclusion::RestoreGapVersusClickhouse)
            && hour_excluded(org, Some(project), hour, std::slice::from_ref(span))
    })
}

// ADR-0001. A cursor can retain an earlier generation's position. Only
// None is bottom, never a zero coordinate.
pub(super) fn valid_cut(cut: Option<Position>, epoch: i32) -> bool {
    (1..=8_388_607).contains(&epoch)
        && cut.is_none_or(|position| crate::restore::core::valid_position(position, epoch))
}

fn window_bound(snapshot: &LedgerSnapshot) -> bool {
    let request = &snapshot.request;
    let active = &snapshot.active;
    if active.activation_id.is_nil()
        || active.dataset_id != request.dataset_id
        || !valid_cut(snapshot.required_cut, active.epoch)
    {
        return false;
    }
    match &snapshot.window {
        WindowConsistency::NotApplicable(na) => {
            na.restore_operation_id == request.operation_id
                && na.organization_scope == OrganizationScope::All
                && na.active == *active
                && na.active
                    == (OriginIdentity {
                        dataset_id: request.dataset_id,
                        activation_id: request.activation_id,
                        epoch: request.epoch,
                    })
        }
        WindowConsistency::VerifiedSeed(seed) => {
            let boundary = match (seed.cut_txid, seed.cut_seq) {
                (Some(txid), Some(seq)) => Some(Position { txid, seq }),
                (None, None) => None,
                _ => return false,
            };
            seed.operation_id == request.operation_id
                && seed.organization_scope == OrganizationScope::All
                && seed.target == *active
                && request.epoch.checked_add(1) == Some(active.epoch)
                && request.activation_id != active.activation_id
                && !seed.seed_receipt_id.is_nil()
                && !seed.input_receipt_id.is_nil()
                && !seed.marker_receipt_id.is_nil()
                && seed.cp_snapshot_hash != [0; 32]
                && boundary == snapshot.required_cut
        }
    }
}

pub(super) fn bound(snapshot: &LedgerSnapshot) -> bool {
    let request = &snapshot.request;
    let cp = &snapshot.cp_receipt;
    let active_request = HourlyEvidenceRequest {
        dataset_id: snapshot.active.dataset_id,
        activation_id: snapshot.active.activation_id,
        epoch: snapshot.active.epoch,
        ..request.clone()
    };
    let source = &snapshot.source_receipt;
    request.organization_scope == OrganizationScope::All
        && !request.operation_id.is_nil()
        && !request.activation_id.is_nil()
        && !request.dataset_id.is_nil()
        && valid_cut(snapshot.required_cut, request.epoch)
        && request.from_hour < request.to_hour
        && aligned(request.from_hour)
        && aligned(request.to_hour)
        && request.to_hour - request.from_hour <= Duration::days(62)
        && source.request == *request
        && cp.request == active_request
        && snapshot.scope_pin == super::scope_digest(snapshot)
        && source.cut == cp.cut
        && valid_cut(cp.cut, snapshot.active.epoch)
        && cp.cut >= snapshot.required_cut
        && (cp.cut.is_some() || snapshot.cp.rows.is_empty())
        && snapshot.source.seed_generations
            == u32::from(matches!(
                snapshot.window,
                WindowConsistency::VerifiedSeed(_)
            ))
        && cp.digest != [0; 32]
        && super::binding::cp_digest(snapshot) == Some(cp.digest)
        && snapshot.cp.kind == ActualsKind::SeedVerification
        && snapshot.cp.operation_id == request.operation_id
        && snapshot.cp.scope == OrganizationScope::All
        && !snapshot.organizations.is_empty()
        && !snapshot.organizations.iter().any(|id| id.is_nil())
        && !snapshot.production_environments.is_empty()
        && !snapshot
            .production_environments
            .iter()
            .any(|id| id.is_nil())
        && snapshot.exclusions.iter().all(|span| {
            span.from <= span.to
                && (span.reason == ReconcileExclusion::LedgerGap
                    || span.project_id.is_some()
                    || span.organization_id.is_some())
        })
        && window_bound(snapshot)
}

/// A source segment cannot expand its own interval, repeat a key or move
/// the cursor backwards. S17 checks the chain, origin, kind, and final cut.
pub(super) fn valid_segments(snapshot: &LedgerSnapshot) -> bool {
    snapshot
        .source
        .body
        .iter()
        .chain(&snapshot.source.increments)
        .all(|part| {
            let mut keys = BTreeSet::new();
            part.sha256 != [0; 32]
                && part.sha256 == super::segment_digest(&snapshot.request, part)
                && part.from_hour < part.to_hour
                && aligned(part.from_hour)
                && aligned(part.to_hour)
                && valid_cut(part.to_cut, part.origin.epoch)
                && (part.to_cut.is_some() || (part.rows.is_empty() && part.from_cut.is_none()))
                && part.from_cut.is_none_or(|from| {
                    valid_cut(Some(from), part.origin.epoch) && Some(from) < part.to_cut
                })
                && part.rows.iter().all(|row| {
                    row.billable >= 0
                        && row.diagnostic >= 0
                        && aligned(row.hour_utc)
                        && row.hour_utc >= part.from_hour
                        && row.hour_utc < part.to_hour
                        && matches!(row.env_kind.as_str(), "production" | "staging")
                        && matches!(
                            row.source_class.as_str(),
                            "public_browser" | "trusted_server"
                        )
                        && keys.insert((
                            row.organization_id,
                            row.project_id,
                            row.hour_utc,
                            &row.env_kind,
                            &row.source_class,
                        ))
                })
        })
}

// S17 compares projects. Keep the two source classes independent too:
// shifting billable events between browser and server cannot cancel.
type Dimensions = BTreeMap<GapKey, i128>;

fn cp_counts(snapshot: &LedgerSnapshot, differences: &mut Dimensions) -> Result<Counts, Outcome> {
    let mut wide = BTreeMap::<Key, i128>::new();
    let mut keys = BTreeSet::new();
    for row in &snapshot.cp.rows {
        let key = &row.key;
        let project = snapshot
            .cp
            .tombstones
            .get(&key.project_id)
            .copied()
            .unwrap_or(key.project_id);
        let grain = (key.organization_id, project, key.hour_utc);
        if !keys.insert(key)
            || !in_scope(snapshot, grain)
            || !matches!(key.env_kind.as_str(), "production" | "staging")
            || !matches!(
                key.source_class.as_str(),
                "public_browser" | "trusted_server"
            )
            || row.open < 0
            || row.sealed < 0
        {
            return Err(unavailable("ledger_cp_counts"));
        }
        if key.env_kind == "production" && !excluded(snapshot, grain, false) {
            // Credits belong to a window, never to an hour. Preserve the
            // sign of corrections until the final checked conversion.
            let units = i128::from(row.open)
                + i128::from(row.sealed)
                + i128::from(row.late)
                + i128::from(row.correction);
            *wide.entry(grain).or_default() += units;
            let mapped = GapKey {
                project_id: project,
                ..key.clone()
            };
            *differences.entry(mapped).or_default() -= units;
        }
    }
    wide.into_iter()
        .map(|(key, value)| {
            i64::try_from(value)
                .map(|count| (key, count))
                .map_err(|_| unavailable("ledger_cp_overflow"))
        })
        .collect()
}

pub(super) fn control(snapshot: &LedgerSnapshot) -> Result<Counts, Outcome> {
    let missing = || unavailable("ledger_hourly_evidence_unavailable");
    if !bound(snapshot) || !valid_segments(snapshot) {
        return Err(missing());
    }
    let request = &snapshot.request;
    let transition = match snapshot.window {
        WindowConsistency::VerifiedSeed(_) => Some((&snapshot.active, snapshot.required_cut)),
        WindowConsistency::NotApplicable(_) => None,
    };
    let mut evidence = replay_evidence(
        request,
        snapshot.cp_receipt.cut,
        &snapshot.source,
        transition,
    );
    let HourlyEvidence::Covered(covered) = &mut evidence else {
        return Err(missing());
    };
    if covered.source_snapshot_id != hex(&snapshot.source_receipt.digest) {
        return Err(missing());
    }
    // Guard S17's per-project aggregation against saturation.
    let mut totals = Counts::new();
    for row in &covered.rows {
        let key = (row.organization_id, row.project_id, row.hour_utc);
        if !in_scope(snapshot, key) {
            return Err(missing());
        }
        if row.env_kind == "production" {
            let units = totals.entry(key).or_default();
            *units = units.checked_add(row.billable).ok_or_else(missing)?;
        }
    }
    covered.rows.retain(|row| {
        row.env_kind == "production"
            && !excluded(
                snapshot,
                (row.organization_id, row.project_id, row.hour_utc),
                false,
            )
    });
    let mut differences = Dimensions::new();
    for row in &covered.rows {
        let key = GapKey {
            organization_id: row.organization_id,
            project_id: row.project_id,
            env_kind: row.env_kind.clone(),
            source_class: row.source_class.clone(),
            hour_utc: row.hour_utc,
        };
        *differences.entry(key).or_default() += i128::from(row.billable);
    }
    let counts = cp_counts(snapshot, &mut differences)?;
    let control: Vec<_> = counts
        .iter()
        .map(
            |(&(organization_id, project, hour_utc), &units)| HourCount {
                organization_id,
                project_id: Some(project),
                hour_utc,
                units,
            },
        )
        .collect();
    let hours: Vec<_> = (0..(request.to_hour - request.from_hour).num_hours())
        .map(|h| request.from_hour + Duration::hours(h))
        .collect();
    match verify15(request, &evidence, &snapshot.window, &control, &hours) {
        Verify15::Pass => {
            let count = differences.values().filter(|units| **units != 0).count();
            if count > 0 {
                Err(failed(
                    "ledger_dimensions_mismatch",
                    json!({"dimensions": count}),
                ))
            } else {
                Ok(counts)
            }
        }
        Verify15::Incomplete(_) => Err(missing()),
        Verify15::Mismatch { hours } => {
            Err(failed("ledger_hourly_mismatch", json!({"hours": hours})))
        }
    }
}

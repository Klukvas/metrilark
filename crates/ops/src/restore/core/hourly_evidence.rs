//! Restore step 15, the hourly proof (metering.md «Verify15/daily», R5):
//! one side is the journal source the actor held — the original true-hourly
//! body plus the exact retained increments up to the cut, no gap and no
//! overlap — the other is the CP's per-hour counts at the same cut. A window
//! total is never split into hours: a folded seed body, a second seed in the
//! chain, a missing body, an increment gap or another cut is `Unavailable`,
//! and the restore stays INCOMPLETE. A covered hour that disagrees is the
//! ordinary quota mismatch, even when the window totals agree.
//!
//! `WindowConsistency` is checked too and does not replace the hours:
//! `NotApplicable` only for a live journal this restore did not change.
//! Step 16 (unpause, full-RTO success) follows only a `Pass`.

use super::adjudication::Position;
use super::{aligned_hour as aligned, valid_position};
use crate::restore::cp_restore::ledger::{hex, sha256};
use chrono::{DateTime, Utc};
use metrilark_metering::{
    CoveredEvidence, HourCount, HourlyEvidence, HourlyEvidenceRequest, HourlyRow,
    OrganizationScope, OriginIdentity, SourceCut, UnavailableEvidence, UnavailableReason,
    WindowConsistency, WindowConsistencyError, covered_to_hour_counts, verify_with_covered_hours,
};
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegmentKind {
    TrueHourly,
    /// Window-start totals of a prior seed: never evidence of one hour.
    FoldedSeed,
}

/// One held body or retained increment: the rows accepted in `(from, to]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceSegment {
    pub kind: SegmentKind,
    pub origin: OriginIdentity,
    pub from_cut: Option<Position>,
    /// Paired bottom is evidence only on the explicit, empty first body.
    pub to_cut: Option<Position>,
    pub from_hour: DateTime<Utc>,
    pub to_hour: DateTime<Utc>,
    pub rows: Vec<HourlyRow>,
    pub sha256: [u8; 32],
}

/// What the actor holds for one restore: the body, the increments after it
/// in order, and how many seed operations the chain went through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldSource {
    pub body: Option<SourceSegment>,
    pub increments: Vec<SourceSegment>,
    pub seed_generations: u32,
}

/// `Covered` for exactly `request` at `cut`, or why not.
pub fn hourly_evidence(
    request: &HourlyEvidenceRequest,
    cut: Position,
    source: &HeldSource,
) -> HourlyEvidence {
    replay_evidence(request, Some(cut), source, None)
}

/// Only the verified seed boundary may change the identity of subsequent
/// increments. The held parent segment itself keeps its original identity.
pub(crate) fn replay_evidence(
    request: &HourlyEvidenceRequest,
    cut: Option<Position>,
    source: &HeldSource,
    transition: Option<(&OriginIdentity, Option<Position>)>,
) -> HourlyEvidence {
    match covered(request, cut, source, transition) {
        Ok(covered) => HourlyEvidence::Covered(covered),
        Err(reason) => HourlyEvidence::Unavailable(UnavailableEvidence {
            request: request.clone(),
            reason,
        }),
    }
}

fn covered(
    request: &HourlyEvidenceRequest,
    cut: Option<Position>,
    source: &HeldSource,
    transition: Option<(&OriginIdentity, Option<Position>)>,
) -> Result<CoveredEvidence, UnavailableReason> {
    let body = source.body.as_ref().ok_or(UnavailableReason::MissingBody)?;
    if source.seed_generations >= 2 || (transition.is_some() && source.seed_generations != 1) {
        return Err(UnavailableReason::InsufficientEvidence);
    }
    let segments: Vec<&SourceSegment> = std::iter::once(body).chain(&source.increments).collect();
    check_chain(request, body, &source.increments, transition)?;
    let target = transition.map(|(active, _)| active);
    if source.increments.last().unwrap_or(body).to_cut != cut {
        return Err(UnavailableReason::CutMismatch);
    }
    Ok(CoveredEvidence {
        request: request.clone(),
        source_cut: SourceCut {
            dataset_id: request.dataset_id,
            activation_id: target.map_or(request.activation_id, |o| o.activation_id),
            epoch: target.map_or(request.epoch, |o| o.epoch),
            txid: cut.map(|position| position.txid),
            seq: cut.map(|position| position.seq),
        },
        source_snapshot_id: snapshot_id(&segments),
        rows: summed_rows(request, &segments)?,
    })
}

/// A bottom cursor and the absence of a segment are different states.
/// Only a segment ending at the exact seed cut changes the next origin.
fn check_chain(
    request: &HourlyEvidenceRequest,
    body: &SourceSegment,
    increments: &[SourceSegment],
    transition: Option<(&OriginIdentity, Option<Position>)>,
) -> Result<(), UnavailableReason> {
    let origin = OriginIdentity {
        dataset_id: request.dataset_id,
        activation_id: request.activation_id,
        epoch: request.epoch,
    };
    if request.operation_id.is_nil()
        || origin.dataset_id.is_nil()
        || origin.activation_id.is_nil()
        || !(1..=8_388_607).contains(&origin.epoch)
        || transition.is_some_and(|(active, _)| {
            active.dataset_id != origin.dataset_id
                || active.activation_id.is_nil()
                || active.activation_id == origin.activation_id
                || active.epoch != origin.epoch + 1
                || active.epoch > 8_388_607
        })
    {
        return Err(UnavailableReason::UnknownOrigin);
    }
    if request.from_hour >= request.to_hour
        || !aligned(request.from_hour)
        || !aligned(request.to_hour)
        || body.from_hour > request.from_hour
    {
        return Err(UnavailableReason::OutsideCoverage);
    }

    let mut previous: Option<&SourceSegment> = None;
    let mut through_hour = body.to_hour;
    let mut expected = &origin;
    let mut pending = transition;
    for segment in std::iter::once(body).chain(increments) {
        if &segment.origin != expected {
            return Err(UnavailableReason::UnknownOrigin);
        }
        if segment.kind == SegmentKind::FoldedSeed {
            return Err(UnavailableReason::FoldedOnly);
        }
        if segment.sha256 == [0; 32]
            || segment.from_hour >= segment.to_hour
            || !aligned(segment.from_hour)
            || !aligned(segment.to_hour)
            || segment
                .rows
                .iter()
                .any(|row| row.hour_utc < segment.from_hour || row.hour_utc >= segment.to_hour)
            || previous.is_some_and(|last| {
                segment.from_cut != last.to_cut || segment.from_hour > through_hour
            })
        {
            return Err(UnavailableReason::InsufficientEvidence);
        }
        match segment.to_cut {
            None if previous.is_none() && segment.from_cut.is_none() && segment.rows.is_empty() => {
            }
            Some(to)
                if valid_position(to, expected.epoch)
                    && segment
                        .from_cut
                        .is_none_or(|from| valid_position(from, expected.epoch) && from < to) => {}
            _ => return Err(UnavailableReason::CutMismatch),
        }
        if let Some((active, boundary)) = pending {
            if segment.to_cut > boundary {
                return Err(UnavailableReason::CutMismatch);
            }
            if segment.to_cut == boundary {
                expected = active;
                pending = None;
            }
        }
        through_hour = through_hour.max(segment.to_hour);
        previous = Some(segment);
    }
    if pending.is_some() {
        return Err(UnavailableReason::CutMismatch);
    }
    if through_hour < request.to_hour {
        return Err(UnavailableReason::OutsideCoverage);
    }
    Ok(())
}

type RowKey = (Uuid, Uuid, String, String, DateTime<Utc>);

/// Rows of the requested hours and scope, summed over the segments.
fn summed_rows(
    request: &HourlyEvidenceRequest,
    segments: &[&SourceSegment],
) -> Result<Vec<HourlyRow>, UnavailableReason> {
    let mut sums: BTreeMap<RowKey, (i64, i64)> = BTreeMap::new();
    let rows = segments.iter().flat_map(|segment| &segment.rows);
    for row in rows.filter(|row| in_request(request, row)) {
        let key = (
            row.organization_id,
            row.project_id,
            row.env_kind.clone(),
            row.source_class.clone(),
            row.hour_utc,
        );
        let sum = sums.entry(key).or_default();
        sum.0 = sum
            .0
            .checked_add(row.billable)
            .ok_or(UnavailableReason::Other)?;
        sum.1 = sum
            .1
            .checked_add(row.diagnostic)
            .ok_or(UnavailableReason::Other)?;
    }
    Ok(sums
        .into_iter()
        .map(|(key, (billable, diagnostic))| HourlyRow {
            organization_id: key.0,
            project_id: key.1,
            env_kind: key.2,
            source_class: key.3,
            hour_utc: key.4,
            billable,
            diagnostic,
        })
        .collect())
}

fn in_request(request: &HourlyEvidenceRequest, row: &HourlyRow) -> bool {
    let in_scope = match request.organization_scope {
        OrganizationScope::All => true,
        OrganizationScope::One(organization) => row.organization_id == organization,
    };
    in_scope && row.hour_utc >= request.from_hour && row.hour_utc < request.to_hour
}

fn snapshot_id(segments: &[&SourceSegment]) -> String {
    let joined: Vec<u8> = segments.iter().flat_map(|segment| segment.sha256).collect();
    hex(&sha256(&joined))
}

/// The verify-15 outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verify15 {
    Pass,
    /// Covered hours whose source and CP counts differ.
    Mismatch {
        hours: Vec<DateTime<Utc>>,
    },
    /// Coverage alert / insufficient evidence: never a mismatch, never a pass.
    Incomplete(Incomplete),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Incomplete {
    Evidence(UnavailableReason),
    Window(WindowConsistencyError),
}

impl Verify15 {
    /// Step 16 (unpause, full-RTO success) only after a pass.
    pub fn allows_unpause(&self) -> bool {
        *self == Self::Pass
    }
}

/// Covered hours, then `WindowConsistency`, then every hour of every
/// organization and project compared in both directions.
pub fn verify15(
    request: &HourlyEvidenceRequest,
    evidence: &HourlyEvidence,
    consistency: &WindowConsistency,
    control_plane: &[HourCount],
    requested_hours: &[DateTime<Utc>],
) -> Verify15 {
    let covered = match evidence {
        HourlyEvidence::Covered(covered) => covered,
        HourlyEvidence::Unavailable(unavailable) => {
            return Verify15::Incomplete(Incomplete::Evidence(unavailable.reason.clone()));
        }
    };
    if let Err(error) = verify_with_covered_hours(consistency, request, evidence, requested_hours) {
        return Verify15::Incomplete(Incomplete::Window(error));
    }
    let hours = mismatched_hours(&covered_to_hour_counts(covered), control_plane);
    if hours.is_empty() {
        Verify15::Pass
    } else {
        Verify15::Mismatch { hours }
    }
}

type HourKey = (DateTime<Utc>, Uuid, Option<Uuid>);

fn mismatched_hours(source: &[HourCount], control_plane: &[HourCount]) -> Vec<DateTime<Utc>> {
    let mut sides: BTreeMap<HourKey, (i64, i64)> = BTreeMap::new();
    for count in source {
        let key = (count.hour_utc, count.organization_id, count.project_id);
        sides.entry(key).or_default().0 += count.units;
    }
    for count in control_plane {
        let key = (count.hour_utc, count.organization_id, count.project_id);
        sides.entry(key).or_default().1 += count.units;
    }
    let mut hours: Vec<DateTime<Utc>> = sides
        .into_iter()
        .filter(|(_, (source, control_plane))| source != control_plane)
        .map(|((hour, _, _), _)| hour)
        .collect();
    hours.dedup();
    hours
}

#[cfg(test)]
#[path = "hourly_evidence_tests.rs"]
mod tests;

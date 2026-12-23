//! Restore step 9, R7 parent adjudication (ADR-0001 «Recovery до9»;
//! metering.md «Recovery reader4-07»): before any correction, seed or
//! admission the restore proves that nothing the journal accepted is lost
//! below the bound it is about to trust. The proof is the surviving journal
//! highwater H, never the restored CP history: a CP snapshot taken before H
//! was poisoned still carries a clean certificate.
//!
//! The decision needs, all at once: H `known_clear` on the same origin as the
//! suffix and the certificate; the full retained suffix after H's covered
//! cut, every accepted hour (not only `[B, h0]`), whose earliest row is not
//! below H's floor; the certificate bound B not above that floor; and an
//! exact no-loss proof on every ancestry edge that is not the same branch —
//! a lost row and its H marker can vanish together. Anything else is CLOSED.
//! Rows at or below the covered cut are never re-judged by a newer floor.

use super::ordinary::{OrdinaryBound, OrdinaryCertificate};
use crate::restore::cp_restore::ledger::{hex, sha256};
use chrono::{DateTime, Utc};
use metrilark_metering::OriginIdentity;
use serde_json::json;
use uuid::Uuid;

/// The sticky exposure state of H.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ExposureState {
    KnownClear,
    Poisoned,
    Unknown,
}

impl ExposureState {
    pub fn parse(raw: &str) -> Self {
        match raw {
            "known_clear" => Self::KnownClear,
            "poisoned" => Self::Poisoned,
            _ => Self::Unknown,
        }
    }
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(deny_unknown_fields)]
pub struct Position {
    pub txid: u64,
    pub seq: i64,
}

/// H as read under `failover`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParentHighwater {
    pub state: ExposureState,
    pub origin: OriginIdentity,
    /// `None` only for a freshly initialised H (bottom).
    pub covered_cut: Option<Position>,
    pub qualified_floor_p: Option<DateTime<Utc>>,
    pub continuity_id: Option<Uuid>,
}

/// The scan of the retained journal after H's covered cut.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecoverySuffix {
    pub origin: OriginIdentity,
    pub after: Option<Position>,
    /// The authoritative recovery cut: the last scanned record.
    pub cut: Option<Position>,
    pub count: u64,
    pub min_accepted_at: Option<DateTime<Utc>>,
    /// Every accepted hour was scanned, not a filtered range.
    pub all_hours: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeKind {
    SameBranch,
    Rewind,
    Jump,
    Fork,
    DegradedLostTail,
}

/// One edge between the branch the CP knew and the current one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AncestryEdge {
    pub kind: EdgeKind,
    pub exact_no_loss_proof: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Closed {
    HighwaterMissing,
    CertificateMismatch,
    NotKnownClear(ExposureState),
    ForeignOrigin,
    ContinuityMismatch,
    NoFloor,
    BoundAboveFloor,
    CertificateAheadOfHighwater,
    SuffixNotAtCut,
    SuffixIncomplete,
    SuffixShape,
    MinBelowFloor,
    UnprovedEdge(EdgeKind),
}

/// What the corrections may trust, bound into the gap proof's exposure receipt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Adjudicated {
    pub bound: OrdinaryBound,
    pub origin: OriginIdentity,
    pub covered_cut: Option<Position>,
    pub floor_p: DateTime<Utc>,
    pub continuity_id: Uuid,
    pub suffix_cut: Option<Position>,
    pub suffix_count: u64,
    pub suffix_min: Option<DateTime<Utc>>,
    pub sha256: [u8; 32],
}

/// The R7 decision. `certificate` is the R6 certificate already accepted
/// as the ordinary bound; `highwater` is `None` when the row is missing.
pub fn adjudicate(
    highwater: Option<&ParentHighwater>,
    certificate: &OrdinaryCertificate,
    bound: OrdinaryBound,
    suffix: &RecoverySuffix,
    ancestry: &[AncestryEdge],
) -> Result<Adjudicated, Closed> {
    let highwater = highwater.ok_or(Closed::HighwaterMissing)?;
    if highwater.state != ExposureState::KnownClear {
        return Err(Closed::NotKnownClear(highwater.state));
    }
    if certificate.certificate_id != bound.certificate_id
        || super::ordinary::ordinary_lower_bound(Some(certificate), &[]) != Ok(bound)
    {
        return Err(Closed::CertificateMismatch);
    }
    if highwater.origin != certificate.origin || highwater.origin != suffix.origin {
        return Err(Closed::ForeignOrigin);
    }
    if let Some(edge) = ancestry.iter().find(|edge| !edge_proven(edge)) {
        return Err(Closed::UnprovedEdge(edge.kind));
    }
    let (floor_p, continuity_id) = bound_below_floor(highwater, certificate, bound)?;
    check_suffix(highwater, suffix, floor_p)?;
    if Some(certificate.cursor) > highwater.covered_cut {
        return Err(Closed::CertificateAheadOfHighwater);
    }
    Ok(seal(bound, highwater, floor_p, continuity_id, suffix))
}

fn edge_proven(edge: &AncestryEdge) -> bool {
    edge.kind == EdgeKind::SameBranch || edge.exact_no_loss_proof
}

/// B ≤ H's floor, and the certificate's floor not past H's: H commits
/// before CP accounting, so a CP crash leaves the certificate behind, never ahead.
fn bound_below_floor(
    highwater: &ParentHighwater,
    certificate: &OrdinaryCertificate,
    bound: OrdinaryBound,
) -> Result<(DateTime<Utc>, Uuid), Closed> {
    let (Some(floor_p), Some(continuity_id)) =
        (highwater.qualified_floor_p, highwater.continuity_id)
    else {
        return Err(Closed::NoFloor);
    };
    if certificate.continuity_id != continuity_id {
        return Err(Closed::ContinuityMismatch);
    }
    if bound.ordinary_until > floor_p {
        return Err(Closed::BoundAboveFloor);
    }
    if certificate.floor_p > floor_p {
        return Err(Closed::CertificateAheadOfHighwater);
    }
    Ok((floor_p, continuity_id))
}

pub(crate) fn check_suffix(
    highwater: &ParentHighwater,
    suffix: &RecoverySuffix,
    floor_p: DateTime<Utc>,
) -> Result<(), Closed> {
    if suffix.after != highwater.covered_cut {
        return Err(Closed::SuffixNotAtCut);
    }
    if !suffix.all_hours {
        return Err(Closed::SuffixIncomplete);
    }
    let empty = suffix.count == 0;
    let shape_ok = [suffix.after, suffix.cut]
        .into_iter()
        .flatten()
        .all(|pos| super::valid_position(pos, suffix.origin.epoch))
        && empty == suffix.cut.is_none()
        && empty == suffix.min_accepted_at.is_none()
        && suffix
            .cut
            .is_none_or(|cut| suffix.after.is_none_or(|after| cut > after));
    if !shape_ok {
        return Err(Closed::SuffixShape);
    }
    if suffix.min_accepted_at.is_some_and(|min| min < floor_p) {
        return Err(Closed::MinBelowFloor);
    }
    Ok(())
}

fn seal(
    bound: OrdinaryBound,
    highwater: &ParentHighwater,
    floor_p: DateTime<Utc>,
    continuity_id: Uuid,
    suffix: &RecoverySuffix,
) -> Adjudicated {
    let position = |cut: Option<Position>| cut.map(|cut| (cut.txid.to_string(), cut.seq));
    let origin = &highwater.origin;
    let document = json!({
        "certificate_id": bound.certificate_id,
        "ordinary_until": bound.ordinary_until,
        "origin": [origin.dataset_id, origin.activation_id, origin.epoch],
        "covered_cut": position(highwater.covered_cut),
        "floor_p": floor_p,
        "continuity_id": continuity_id,
        "suffix": [position(suffix.cut), suffix.count, suffix.min_accepted_at],
    });
    Adjudicated {
        bound,
        origin: origin.clone(),
        covered_cut: highwater.covered_cut,
        floor_p,
        continuity_id,
        suffix_cut: suffix.cut,
        suffix_count: suffix.count,
        suffix_min: suffix.min_accepted_at,
        sha256: sha256(document.to_string().as_bytes()),
    }
}

impl Adjudicated {
    /// The exposure receipt's digest in the helpers' hex form.
    pub fn sha256_hex(&self) -> String {
        hex(&self.sha256)
    }
}

#[cfg(test)]
#[path = "adjudication_tests.rs"]
mod tests;

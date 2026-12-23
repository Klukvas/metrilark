//! Reject an inconsistent batch before the first irreversible adjustment.
use super::{
    ControlPlaneActuals, GapCorrection, GapError, GapKey, GapProof, correction_units,
    evidence_request,
};
use crate::restore::core::{adjudication::Position, aligned_hour, valid_position};
use chrono::{DateTime, Duration, Utc};
use metrilark_metering::{CoveredEvidence, OrganizationScope};

pub(super) fn proof(p: &GapProof) -> Result<(), GapError> {
    let held = &p.held;
    let (Some(txid), Some(seq)) = (held.txid, held.seq) else {
        return Err(GapError::NoCertificate);
    };
    if p.operation_id.is_nil()
        || p.ordinary_certificate_id.is_nil()
        || held.dataset_id.is_nil()
        || held.activation_id.is_nil()
        || !valid_position(
            Position {
                txid: u64::try_from(txid).map_err(|_| GapError::Evidence("invalid_proof"))?,
                seq,
            },
            held.epoch,
        )
        || matches!(p.scope, OrganizationScope::One(id) if id.is_nil())
        || [p.source, p.actuals, p.exposure]
            .iter()
            .any(|r| r.id.is_nil() || r.sha256 == [0; 32])
    {
        return Err(GapError::Evidence("invalid_proof"));
    }
    if !aligned_hour(p.from_hour)
        || !aligned_hour(p.to_hour)
        || p.from_hour >= p.to_hour
        || p.to_hour - p.from_hour > Duration::days(62)
        || p.h0_hour
            .is_some_and(|h| !aligned_hour(h) || !(p.from_hour..p.to_hour).contains(&h))
    {
        return Err(GapError::Evidence("invalid_interval"));
    }
    Ok(())
}

pub(super) fn source(p: &GapProof, covered: &CoveredEvidence) -> Result<(), GapError> {
    if covered.request != evidence_request(p) {
        return Err(GapError::Evidence("request_mismatch"));
    }
    let cut = &covered.source_cut;
    let valid = match (cut.txid, cut.seq) {
        (None, None) => covered.rows.is_empty(),
        (Some(txid), Some(seq)) => valid_position(Position { txid, seq }, cut.epoch),
        _ => false,
    };
    if cut.dataset_id != p.held.dataset_id
        || cut.activation_id != p.held.activation_id
        || cut.epoch != p.held.epoch
        || !valid
        || covered.source_snapshot_id.trim().is_empty()
    {
        return Err(GapError::Evidence("source_mismatch"));
    }
    Ok(())
}

pub(super) fn key(p: &GapProof, k: &GapKey) -> Result<(), GapError> {
    if matches!(p.scope, OrganizationScope::One(id) if k.organization_id != id) {
        return Err(GapError::Evidence("organization_scope"));
    }
    if k.organization_id.is_nil()
        || k.project_id.is_nil()
        || !matches!(k.env_kind.as_str(), "production" | "staging")
        || !matches!(k.source_class.as_str(), "public_browser" | "trusted_server")
        || !aligned_hour(k.hour_utc)
        || !(p.from_hour..p.to_hour).contains(&k.hour_utc)
    {
        return Err(GapError::Evidence("invalid_key"));
    }
    Ok(())
}

pub(super) fn actuals(
    p: &GapProof,
    cp: &ControlPlaneActuals,
    bound: DateTime<Utc>,
) -> Result<(), GapError> {
    if !aligned_hour(bound) || bound < p.from_hour || bound > p.to_hour {
        return Err(GapError::Evidence("ordinary_bound"));
    }
    for k in cp.net.keys().chain(cp.overlap.keys()) {
        key(p, k)?;
    }
    for (k, n) in &cp.overlap {
        if *n < 0 {
            return Err(GapError::NegativeCount);
        }
        if *n != 0 && (k.hour_utc < bound || Some(k.hour_utc) != p.h0_hour) {
            return Err(GapError::OverlapOutsideH0);
        }
    }
    Ok(())
}

pub(super) fn overlap(p: &GapProof, k: &GapKey, source: i64, n: i64) -> Result<(), GapError> {
    if n < 0 || source < 0 {
        return Err(GapError::NegativeCount);
    }
    if n != 0 && Some(k.hour_utc) != p.h0_hour {
        return Err(GapError::OverlapOutsideH0);
    }
    if n > source {
        return Err(GapError::Evidence("overlap_exceeds_source"));
    }
    Ok(())
}

pub(super) fn correction(p: &GapProof, c: &GapCorrection) -> Result<(), GapError> {
    key(p, &c.key)?;
    if p.h0_hour.is_some_and(|h| c.key.hour_utc > h) {
        return Err(GapError::Evidence("after_h0"));
    }
    overlap(p, &c.key, c.source_units, c.retained_overlap_units)?;
    if c.units <= 0
        || correction_units(
            c.source_units,
            c.expected_cp_units,
            c.retained_overlap_units,
        )? != c.units
    {
        return Err(GapError::Evidence("correction_mismatch"));
    }
    Ok(())
}

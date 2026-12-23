//! Restore step 9, hours the control plane lost (metering.md «Восстановление
//! после потери CP», R7 fixes 1/3/4): the journal's billable counts from
//! `journal.quota_usage_hourly` (read under `failover`) against the live CP
//! net of the same key and hour give `max(0, source − CP net − overlap)`,
//! computed wide and only then fitted into BIGINT. Every positive correction
//! goes to the 7-argument `ledger_restore_gap` under `cp_restore` with its
//! proof; the helper re-checks the formula, the stored ordinary bound and the
//! certificate chain, and an exact retry returns the same adjustment.
//!
//! The CP net, the overlap and the receipts come from the caller (R6
//! `seed_gap_actuals` and the R7 adjudication, S17); hours before the
//! ordinary bound are the ordinary certificate's and never corrected here.

#[path = "gap_validation.rs"]
mod validation;

use super::hex;
use crate::restore::journal::hourly::quota_usage_hourly;
use chrono::{DateTime, Utc};
use metrilark_metering::{
    CoveredEvidence, HourlyError, HourlyEvidence, HourlyEvidenceRequest, OrganizationScope,
    UnavailableReason, ordinary_bound_supported, ordinary_until_for_processed,
};
use metrilark_processing::sqlx_error_class;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use thiserror::Error;
use uuid::Uuid;

/// The helper's limit on the proof document.
pub const PROOF_MAX_BYTES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum GapError {
    /// No ordinary certificate can be proven: nothing is minted or corrected.
    #[error("no_certificate")]
    NoCertificate,
    #[error("hourly evidence unavailable: {0:?}")]
    EvidenceUnavailable(UnavailableReason),
    #[error("hourly evidence: {0}")]
    Evidence(&'static str),
    #[error("source and overlap counts must be nonnegative")]
    NegativeCount,
    #[error("correction overflows BIGINT")]
    Overflow,
    #[error("overlap only allowed at h0")]
    OverlapOutsideH0,
    #[error("proof exceeds {PROOF_MAX_BYTES} bytes")]
    ProofTooLarge,
    #[error("ledger_restore_gap: {class} ({sqlstate})")]
    Dispatch {
        class: &'static str,
        sqlstate: String,
    },
}

impl From<HourlyError> for GapError {
    fn from(error: HourlyError) -> Self {
        Self::Evidence(match error {
            HourlyError::InvalidInterval => "invalid_interval",
            HourlyError::Sql(_) => "journal_read_failed",
            HourlyError::UnexpectedShape => "unexpected_shape",
        })
    }
}

/// The ledger cursor the proof was taken at (the rebase source or the cursor).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldCursor {
    pub dataset_id: Uuid,
    pub activation_id: Uuid,
    pub epoch: i32,
    pub txid: Option<i64>,
    pub seq: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Receipt {
    pub id: Uuid,
    pub sha256: [u8; 32],
}

/// Everything the helper binds into its input digest besides the key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GapProof {
    pub operation_id: Uuid,
    pub ordinary_certificate_id: Uuid,
    pub held: HeldCursor,
    pub actuals: Receipt,
    pub source: Receipt,
    pub exposure: Receipt,
    pub scope: OrganizationScope,
    pub from_hour: DateTime<Utc>,
    pub to_hour: DateTime<Utc>,
    pub h0_hour: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GapKey {
    pub organization_id: Uuid,
    pub project_id: Uuid,
    pub env_kind: String,
    pub source_class: String,
    pub hour_utc: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GapCorrection {
    pub key: GapKey,
    pub units: i64,
    pub expected_cp_units: i64,
    pub source_units: i64,
    pub retained_overlap_units: i64,
}

/// The ordinary bound from the processed position: the exclusive UTC hour
/// of `processed_until`, valid only up to `sealed_until + 1h` (the last
/// sealed key is inclusive). Anything else has no certificate.
pub fn ordinary_until(
    processed_until: DateTime<Utc>,
    sealed_until: Option<DateTime<Utc>>,
) -> Result<DateTime<Utc>, GapError> {
    let bound = ordinary_until_for_processed(processed_until);
    if ordinary_bound_supported(bound, sealed_until) {
        Ok(bound)
    } else {
        Err(GapError::NoCertificate)
    }
}

/// `max(0, source − CP net − overlap)` in 128 bits, then fitted into BIGINT;
/// the CP net is signed (manual negatives stay), source and overlap are not.
pub fn correction_units(source: i64, cp_net: i64, overlap: i64) -> Result<i64, GapError> {
    if source < 0 || overlap < 0 {
        return Err(GapError::NegativeCount);
    }
    let wide = i128::from(source) - i128::from(cp_net) - i128::from(overlap);
    i64::try_from(wide.max(0)).map_err(|_| GapError::Overflow)
}

/// The CP side of one key and hour, from the caller's actuals.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ControlPlaneActuals {
    pub net: BTreeMap<GapKey, i64>,
    pub overlap: BTreeMap<GapKey, i64>,
}

/// The positive corrections for a covered evidence of exactly the proof's
/// interval and scope; hours before `ordinary_until` are skipped.
pub fn plan_corrections(
    proof: &GapProof,
    evidence: &HourlyEvidence,
    actuals: &ControlPlaneActuals,
    ordinary_until: DateTime<Utc>,
) -> Result<Vec<GapCorrection>, GapError> {
    let covered = covered_for(proof, evidence)?;
    validation::actuals(proof, actuals, ordinary_until)?;
    let mut corrections = Vec::new();
    let mut sources = BTreeMap::new();
    for row in &covered.rows {
        let key = GapKey {
            organization_id: row.organization_id,
            project_id: row.project_id,
            env_kind: row.env_kind.clone(),
            source_class: row.source_class.clone(),
            hour_utc: row.hour_utc,
        };
        let overlap = actuals.overlap.get(&key).copied().unwrap_or(0);
        validation::key(proof, &key)?;
        if row.diagnostic < 0 {
            return Err(GapError::NegativeCount);
        }
        validation::overlap(proof, &key, row.billable, overlap)?;
        if sources.insert(key, row.billable).is_some() {
            return Err(GapError::Evidence("duplicate_key"));
        }
    }
    if actuals
        .overlap
        .iter()
        .any(|(key, n)| *n != 0 && !sources.contains_key(key))
    {
        return Err(GapError::Evidence("missing_overlap_source"));
    }
    // A covered but absent source key has zero accepted units. A signed
    // negative CP correction can still make its restore amount positive.
    for key in actuals.net.keys() {
        sources.entry(key.clone()).or_default();
    }
    for (key, source_units) in sources {
        if key.hour_utc < ordinary_until || proof.h0_hour.is_some_and(|h| key.hour_utc > h) {
            continue;
        }
        let retained_overlap_units = actuals.overlap.get(&key).copied().unwrap_or_default();
        let expected_cp_units = actuals.net.get(&key).copied().unwrap_or_default();
        let units = correction_units(source_units, expected_cp_units, retained_overlap_units)?;
        if units > 0 {
            corrections.push(GapCorrection {
                key,
                units,
                expected_cp_units,
                source_units,
                retained_overlap_units,
            });
        }
    }
    Ok(corrections)
}

fn covered_for<'a>(
    proof: &GapProof,
    evidence: &'a HourlyEvidence,
) -> Result<&'a CoveredEvidence, GapError> {
    let covered = match evidence {
        HourlyEvidence::Covered(covered) => covered,
        HourlyEvidence::Unavailable(unavailable) => {
            return Err(GapError::EvidenceUnavailable(unavailable.reason.clone()));
        }
    };
    validation::proof(proof)?;
    validation::source(proof, covered)?;
    Ok(covered)
}

/// The evidence request for the proof's interval and scope.
pub fn evidence_request(proof: &GapProof) -> HourlyEvidenceRequest {
    HourlyEvidenceRequest {
        operation_id: proof.operation_id,
        dataset_id: proof.held.dataset_id,
        activation_id: proof.held.activation_id,
        epoch: proof.held.epoch,
        from_hour: proof.from_hour,
        to_hour: proof.to_hour,
        organization_scope: proof.scope.clone(),
    }
}

/// Pin the pre-adjustment projection, including the retained overlap, to
/// the exact operation, adjudication, source and lower/upper bounds. Check
/// this even if a changed projection would result in no database calls.
pub fn actuals_sha256(
    proof: &GapProof,
    cp: &ControlPlaneActuals,
    bound: DateTime<Utc>,
) -> [u8; 32] {
    use ring::digest::{Context, SHA256};
    let mut digest = Context::new(&SHA256);
    let held = &proof.held;
    let org = match proof.scope {
        OrganizationScope::All => None,
        OrganizationScope::One(id) => Some(id),
    };
    let mut append = |value: Value| {
        digest.update(value.to_string().as_bytes());
        digest.update(b"\n");
    };
    append(json!([
        "gap-actuals-v1",
        proof.operation_id,
        proof.ordinary_certificate_id,
        held.dataset_id,
        held.activation_id,
        held.epoch,
        held.txid,
        held.seq,
        proof.actuals.id,
        proof.source.id,
        hex(&proof.source.sha256),
        proof.exposure.id,
        hex(&proof.exposure.sha256),
        org,
        proof.from_hour,
        proof.to_hour,
        bound,
        proof.h0_hour
    ]));
    for (kind, rows) in [("net", &cp.net), ("overlap", &cp.overlap)] {
        for (k, n) in rows {
            append(json!([
                kind,
                k.organization_id,
                k.project_id,
                k.env_kind,
                k.source_class,
                k.hour_utc,
                n
            ]));
        }
    }
    let mut result = [0; 32];
    result.copy_from_slice(digest.finish().as_ref());
    result
}

/// Hash the scoped header followed by one JSON array per line. This keeps
/// the temporary allocation bounded independently of the number of rows.
pub fn source_sha256(covered: &CoveredEvidence) -> [u8; 32] {
    use ring::digest::{Context, SHA256};
    let cut = &covered.source_cut;
    let r = &covered.request;
    let org = match r.organization_scope {
        OrganizationScope::All => None,
        OrganizationScope::One(id) => Some(id),
    };
    let mut digest = Context::new(&SHA256);
    let mut append = |value: Value| {
        digest.update(value.to_string().as_bytes());
        digest.update(b"\n");
    };
    append(json!([
        "gap-source-v1",
        r.operation_id,
        r.dataset_id,
        r.activation_id,
        r.epoch,
        r.from_hour,
        r.to_hour,
        org,
        cut.dataset_id,
        cut.activation_id,
        cut.epoch,
        cut.txid,
        cut.seq,
        covered.source_snapshot_id
    ]));
    for row in &covered.rows {
        append(json!([
            row.organization_id,
            row.project_id,
            row.env_kind,
            row.source_class,
            row.hour_utc,
            row.billable,
            row.diagnostic
        ]));
    }
    let mut result = [0; 32];
    result.copy_from_slice(digest.finish().as_ref());
    result
}

/// The helper's proof document for one correction; deterministic, so an
/// exact retry hashes to the stored input digest.
pub fn proof_document(proof: &GapProof, correction: &GapCorrection) -> Result<Value, GapError> {
    validation::proof(proof)?;
    validation::correction(proof, correction)?;
    let (scope, organization) = match proof.scope {
        OrganizationScope::All => ("all", None),
        OrganizationScope::One(id) => ("one", Some(id)),
    };
    let document = json!({
        "operation_id": proof.operation_id,
        "ordinary_certificate_id": proof.ordinary_certificate_id,
        "held_dataset_id": proof.held.dataset_id,
        "held_activation_id": proof.held.activation_id,
        "held_epoch": proof.held.epoch,
        "held_txid": proof.held.txid,
        "held_seq": proof.held.seq,
        "actuals_receipt_id": proof.actuals.id,
        "actuals_sha256": hex(&proof.actuals.sha256),
        "source_receipt_id": proof.source.id,
        "source_sha256": hex(&proof.source.sha256),
        "exposure_source_id": proof.exposure.id,
        "exposure_sha256": hex(&proof.exposure.sha256),
        "organization_scope": scope,
        "organization_id": organization,
        "from_hour": proof.from_hour,
        "to_hour": proof.to_hour,
        "expected_cp_units": correction.expected_cp_units,
        "source_units": correction.source_units,
        "retained_overlap_units": correction.retained_overlap_units,
        "h0_hour": proof.h0_hour,
    });
    if document.to_string().len() > PROOF_MAX_BYTES {
        return Err(GapError::ProofTooLarge);
    }
    Ok(document)
}

/// The control-plane call; the real one is [`CpGapWriter`].
pub trait GapSink {
    fn restore_gap(
        &mut self,
        correction: &GapCorrection,
        proof: &Value,
    ) -> impl Future<Output = Result<Uuid, GapError>> + Send;
}

/// Builds every proof first (a bad one stops before any write), then calls
/// the helper per correction in order; returns the adjustment ids.
pub async fn apply_corrections(
    sink: &mut impl GapSink,
    proof: &GapProof,
    corrections: &[GapCorrection],
) -> Result<Vec<Uuid>, GapError> {
    dispatch(sink, proof, corrections, None).await
}

pub(super) async fn apply_adjudicated(
    sink: &mut impl GapSink,
    proof: &GapProof,
    corrections: &[GapCorrection],
    decision: &crate::restore::core::adjudication::Adjudicated,
) -> Result<Vec<Uuid>, GapError> {
    if decision.bound.certificate_id != proof.ordinary_certificate_id
        || decision.bound.ordinary_until != proof.from_hour
        || decision.origin.dataset_id != proof.held.dataset_id
        || decision.origin.activation_id != proof.held.activation_id
        || decision.origin.epoch != proof.held.epoch
    {
        return Err(GapError::Evidence("decision_mismatch"));
    }
    let position =
        |p: Option<crate::restore::core::adjudication::Position>| p.map(|x| (x.txid, x.seq));
    let exposure = json!({
        "origin":[decision.origin.dataset_id,decision.origin.activation_id,decision.origin.epoch],
        "covered_cut":position(decision.covered_cut),"qualified_floor_p":decision.floor_p,"continuity_id":decision.continuity_id,
        "suffix_cut":position(decision.suffix_cut),"suffix_count":decision.suffix_count,
        "suffix_min":decision.suffix_min,"decision_sha256":decision.sha256_hex()
    });
    dispatch(sink, proof, corrections, Some(exposure)).await
}

async fn dispatch(
    sink: &mut impl GapSink,
    proof: &GapProof,
    corrections: &[GapCorrection],
    exposure: Option<Value>,
) -> Result<Vec<Uuid>, GapError> {
    validation::proof(proof)?;
    let document = |row: &GapCorrection| -> Result<Value, GapError> {
        let mut v = proof_document(proof, row)?;
        if let Some(extra) = &exposure {
            v["exposure"] = extra.clone();
            if v.to_string().len() > PROOF_MAX_BYTES {
                return Err(GapError::ProofTooLarge);
            }
        }
        Ok(v)
    };
    // Two passes avoid retaining a JSON document per key on large replays.
    let mut seen = BTreeSet::new();
    for row in corrections {
        if !seen.insert(&row.key) {
            return Err(GapError::Evidence("duplicate_key"));
        }
        document(row)?;
    }
    let mut adjustments = Vec::with_capacity(corrections.len());
    for row in corrections {
        adjustments.push(sink.restore_gap(row, &document(row)?).await?);
    }
    Ok(adjustments)
}

/// Initial read only. The caller must persist the result and its digest
/// before correction. A new snapshot is not a replay of the held receipt.
pub async fn read_gap_source(
    journal: &PgPool,
    request: HourlyEvidenceRequest,
) -> Result<HourlyEvidence, GapError> {
    let mut connection = journal
        .acquire()
        .await
        .map_err(|error| GapError::from(HourlyError::Sql(error)))?;
    Ok(quota_usage_hourly(&mut connection, request).await?)
}

/// Both initial application and retries consume the same held source.
pub async fn restore_gaps(
    evidence: &HourlyEvidence,
    sink: &mut impl GapSink,
    proof: &GapProof,
    actuals: &ControlPlaneActuals,
    ordinary_until: DateTime<Utc>,
) -> Result<Vec<Uuid>, GapError> {
    let covered = covered_for(proof, evidence)?;
    if source_sha256(covered) != proof.source.sha256 {
        return Err(GapError::Evidence("source_digest"));
    }
    if actuals_sha256(proof, actuals, ordinary_until) != proof.actuals.sha256 {
        return Err(GapError::Evidence("actuals_digest"));
    }
    let corrections = plan_corrections(proof, evidence, actuals, ordinary_until)?;
    apply_corrections(sink, proof, &corrections).await
}

/// `ledger_restore_gap` under the `cp_restore` login the caller opened.
#[derive(Debug, Clone)]
pub struct CpGapWriter {
    pool: PgPool,
}

impl CpGapWriter {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

impl CpGapWriter {
    /// An existing event must correspond to an exact helper retry. Roll
    /// back even on success so a fabricated event can never cause a write.
    pub(crate) async fn replay(
        &mut self,
        correction: &GapCorrection,
        proof: &Value,
    ) -> Result<Uuid, GapError> {
        let mut tx = self.pool.begin().await.map_err(|e| dispatch_error(&e))?;
        let id = Self::call(&mut tx, correction, proof).await?;
        tx.rollback().await.map_err(|e| dispatch_error(&e))?;
        Ok(id)
    }

    async fn call(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        correction: &GapCorrection,
        proof: &Value,
    ) -> Result<Uuid, GapError> {
        let key = &correction.key;
        let row = sqlx::query!(
            "/*cp:restore_ledger_restore_gap*/ SELECT public.ledger_restore_gap($1,$2,$3,$4,$5,$6,$7) AS adjustment_id",
            key.organization_id,
            key.project_id,
            key.env_kind,
            key.source_class,
            key.hour_utc,
            correction.units,
            proof
        )
        .fetch_one(&mut **tx)
        .await
        .map_err(|error| dispatch_error(&error))?;
        row.adjustment_id.ok_or(GapError::Dispatch {
            class: "ledger_restore_gap_no_adjustment",
            sqlstate: String::new(),
        })
    }
}

impl GapSink for CpGapWriter {
    async fn restore_gap(
        &mut self,
        correction: &GapCorrection,
        proof: &Value,
    ) -> Result<Uuid, GapError> {
        let mut tx = self.pool.begin().await.map_err(|e| dispatch_error(&e))?;
        let id = Self::call(&mut tx, correction, proof).await?;
        tx.commit().await.map_err(|e| dispatch_error(&e))?;
        Ok(id)
    }
}

fn dispatch_error(error: &sqlx::Error) -> GapError {
    GapError::Dispatch {
        class: sqlx_error_class(error),
        sqlstate: error
            .as_database_error()
            .and_then(|database| database.code())
            .map(|code| code.into_owned())
            .unwrap_or_default(),
    }
}

#[cfg(test)]
#[path = "gap_tests.rs"]
mod tests;

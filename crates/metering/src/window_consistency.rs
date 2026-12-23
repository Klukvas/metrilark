//! WindowConsistency VerifiedSeed | NotApplicable (R5/R6 remainder).
//!
//! CP-derived seed counts are not an independent hourly side: VerifiedSeed
//! checks window seed consistency (final seed image vs CP seed snapshot +
//! suffix), while Covered hourly evidence remains a separate gate.

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::hourly::{HourlyEvidence, HourlyEvidenceRequest, OrganizationScope};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OriginIdentity {
    pub dataset_id: Uuid,
    pub activation_id: Uuid,
    pub epoch: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedSeed {
    pub operation_id: Uuid,
    pub target: OriginIdentity,
    pub seed_receipt_id: Uuid,
    pub input_receipt_id: Uuid,
    pub marker_receipt_id: Uuid,
    pub cp_snapshot_hash: [u8; 32],
    pub cut_txid: Option<u64>,
    pub cut_seq: Option<i64>,
    pub organization_scope: OrganizationScope,
    /// Window totals from the final seed image (not a per-hour CP fold).
    pub seed_image_window_units: i64,
    /// Final quota_seed CP snapshot window total + exact included post-CP suffix.
    pub cp_seed_snapshot_plus_suffix: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotApplicable {
    pub restore_operation_id: Uuid,
    pub status_receipt_id: Uuid,
    pub active: OriginIdentity,
    pub source_identity_matches: bool,
    pub current_identity_matches: bool,
    pub no_new_seed_operation: bool,
    pub organization_scope: OrganizationScope,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowConsistency {
    VerifiedSeed(VerifiedSeed),
    NotApplicable(NotApplicable),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowConsistencyError {
    SeedWindowMismatch,
    MissingCoveredHours,
    NotApplicablePreconditions,
    ActivationChanged,
    UnknownOrPendingSeed,
}

/// Legal live-unchanged restore → NotApplicable only when identity readbacks
/// match and no new seed operation was created.
pub fn accept_not_applicable(na: &NotApplicable) -> Result<(), WindowConsistencyError> {
    if na.status_receipt_id.is_nil()
        || na.restore_operation_id.is_nil()
        || !(na.source_identity_matches && na.current_identity_matches && na.no_new_seed_operation)
    {
        return Err(WindowConsistencyError::NotApplicablePreconditions);
    }
    Ok(())
}

/// Eligible / new generation requires VerifiedSeed window totals (not hourly PASS).
pub fn accept_verified_seed(seed: &VerifiedSeed) -> Result<(), WindowConsistencyError> {
    if seed.seed_image_window_units != seed.cp_seed_snapshot_plus_suffix {
        return Err(WindowConsistencyError::SeedWindowMismatch);
    }
    Ok(())
}

fn valid_source_cut(covered: &crate::hourly::CoveredEvidence) -> bool {
    let cut = &covered.source_cut;
    if !(1..=8_388_607).contains(&cut.epoch) {
        return false;
    }
    match (cut.txid, cut.seq) {
        (None, None) => covered.rows.is_empty(),
        (Some(txid), Some(seq)) => {
            (1..=i64::MAX as u64).contains(&txid)
                && (1..=i64::from(cut.epoch) * (1_i64 << 40)).contains(&seq)
        }
        _ => false,
    }
}

/// Verify15 / daily: Covered for every requested restored hour, then WindowConsistency.
pub fn verify_with_covered_hours(
    consistency: &WindowConsistency,
    request: &HourlyEvidenceRequest,
    evidence: &HourlyEvidence,
    requested_hours: &[DateTime<Utc>],
) -> Result<(), WindowConsistencyError> {
    let HourlyEvidence::Covered(covered) = evidence else {
        return Err(WindowConsistencyError::MissingCoveredHours);
    };
    let (operation, active, scope) = match consistency {
        WindowConsistency::VerifiedSeed(seed) => {
            (seed.operation_id, &seed.target, &seed.organization_scope)
        }
        WindowConsistency::NotApplicable(na) => {
            if na.active.activation_id != request.activation_id || na.active.epoch != request.epoch
            {
                return Err(WindowConsistencyError::NotApplicablePreconditions);
            }
            (na.restore_operation_id, &na.active, &na.organization_scope)
        }
    };
    if covered.request != *request
        || operation.is_nil()
        || operation != request.operation_id
        || scope != &request.organization_scope
        || active.dataset_id != request.dataset_id
        || covered.source_cut.dataset_id != active.dataset_id
        || covered.source_cut.activation_id != active.activation_id
        || covered.source_cut.epoch != active.epoch
        || !valid_source_cut(covered)
        || request.from_hour >= request.to_hour
    {
        return Err(WindowConsistencyError::MissingCoveredHours);
    }
    // Empty Covered rows are only valid with a proven header/receipt (R5: no []=0).
    if covered.source_snapshot_id.is_empty()
        || covered.source_cut.dataset_id.is_nil()
        || covered.source_cut.activation_id.is_nil()
    {
        return Err(WindowConsistencyError::MissingCoveredHours);
    }
    for hour in requested_hours {
        // An empty hour may be absent. An out-of-scope row cannot enlarge coverage.
        if *hour < request.from_hour || *hour >= request.to_hour {
            return Err(WindowConsistencyError::MissingCoveredHours);
        }
    }
    match consistency {
        WindowConsistency::VerifiedSeed(seed) => accept_verified_seed(seed),
        WindowConsistency::NotApplicable(na) => accept_not_applicable(na),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hourly::{CoveredEvidence, SourceCut, UnavailableEvidence, UnavailableReason};
    use chrono::TimeZone;

    fn hour(h: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 4, 1, h, 0, 0).unwrap()
    }

    fn origin() -> OriginIdentity {
        OriginIdentity {
            dataset_id: Uuid::from_u128(1),
            activation_id: Uuid::from_u128(2),
            epoch: 1,
        }
    }

    fn request() -> HourlyEvidenceRequest {
        HourlyEvidenceRequest {
            operation_id: Uuid::from_u128(9),
            dataset_id: Uuid::from_u128(1),
            activation_id: Uuid::from_u128(2),
            epoch: 1,
            from_hour: hour(10),
            to_hour: hour(12),
            organization_scope: OrganizationScope::All,
        }
    }

    #[test]
    fn verified_seed_requires_window_total_match_not_hourly_fold() {
        let mut seed = VerifiedSeed {
            operation_id: Uuid::from_u128(9),
            target: origin(),
            seed_receipt_id: Uuid::from_u128(3),
            input_receipt_id: Uuid::from_u128(4),
            marker_receipt_id: Uuid::from_u128(5),
            cp_snapshot_hash: [0; 32],
            cut_txid: Some(1),
            cut_seq: Some(1),
            organization_scope: OrganizationScope::All,
            seed_image_window_units: 4_000,
            cp_seed_snapshot_plus_suffix: 4_000,
        };
        assert!(accept_verified_seed(&seed).is_ok());
        seed.cp_seed_snapshot_plus_suffix = 3_999;
        assert_eq!(
            accept_verified_seed(&seed),
            Err(WindowConsistencyError::SeedWindowMismatch)
        );
    }

    #[test]
    fn not_applicable_rejects_new_seed_or_identity_drift() {
        let mut na = NotApplicable {
            restore_operation_id: Uuid::from_u128(7),
            active: origin(),
            status_receipt_id: Uuid::from_u128(150),
            source_identity_matches: true,
            current_identity_matches: true,
            no_new_seed_operation: true,
            organization_scope: OrganizationScope::All,
        };
        assert!(accept_not_applicable(&na).is_ok());
        na.status_receipt_id = Uuid::nil();
        assert!(accept_not_applicable(&na).is_err());
        na.status_receipt_id = Uuid::from_u128(150);
        na.no_new_seed_operation = false;
        assert_eq!(
            accept_not_applicable(&na),
            Err(WindowConsistencyError::NotApplicablePreconditions)
        );
    }

    #[test]
    fn covered_hours_gate_blocks_unavailable_even_with_na() {
        let na = WindowConsistency::NotApplicable(NotApplicable {
            restore_operation_id: request().operation_id,
            active: origin(),
            status_receipt_id: Uuid::from_u128(150),
            source_identity_matches: true,
            current_identity_matches: true,
            no_new_seed_operation: true,
            organization_scope: OrganizationScope::All,
        });
        let req = request();
        let unavailable = HourlyEvidence::Unavailable(UnavailableEvidence {
            request: req.clone(),
            reason: UnavailableReason::FoldedOnly,
        });
        assert_eq!(
            verify_with_covered_hours(&na, &req, &unavailable, &[hour(10)]),
            Err(WindowConsistencyError::MissingCoveredHours)
        );
        let covered = HourlyEvidence::Covered(CoveredEvidence {
            request: req.clone(),
            source_cut: SourceCut {
                dataset_id: Uuid::from_u128(1),
                activation_id: Uuid::from_u128(2),
                epoch: 1,
                txid: Some(1),
                seq: Some(1),
            },
            source_snapshot_id: "snap".into(),
            rows: vec![],
        });
        assert!(verify_with_covered_hours(&na, &req, &covered, &[hour(10)]).is_ok());
        let mut foreign = na.clone();
        let WindowConsistency::NotApplicable(status) = &mut foreign else {
            unreachable!()
        };
        status.restore_operation_id = Uuid::from_u128(7);
        assert!(verify_with_covered_hours(&foreign, &req, &covered, &[hour(10)]).is_err());
        for i in 0..11 {
            let mut other = covered.clone();
            let HourlyEvidence::Covered(body) = &mut other else {
                unreachable!()
            };
            match i {
                0 => body.request.to_hour = hour(11),
                1 => body.request.organization_scope = OrganizationScope::One(Uuid::from_u128(3)),
                2 => body.source_cut.activation_id = Uuid::from_u128(4),
                3 => body.source_cut.epoch += 1,
                4 => body.source_cut.seq = None,
                5 => body.source_cut.txid = Some(0),
                6 => body.source_cut.seq = Some(0),
                7 => body.source_cut.txid = Some(u64::MAX),
                8 => body.source_cut.seq = Some((1_i64 << 40) + 1),
                9 => {
                    body.source_cut.txid = Some(0);
                    body.source_cut.seq = Some(0);
                }
                _ => body.source_cut.dataset_id = Uuid::from_u128(5),
            }
            assert!(verify_with_covered_hours(&na, &req, &other, &[hour(10)]).is_err());
        }
        let mut boundary = covered.clone();
        let HourlyEvidence::Covered(body) = &mut boundary else {
            unreachable!()
        };
        body.source_cut.txid = Some(i64::MAX as u64);
        body.source_cut.seq = Some(1_i64 << 40);
        assert!(verify_with_covered_hours(&na, &req, &boundary, &[hour(10)]).is_ok());
        let empty_proof = HourlyEvidence::Covered(CoveredEvidence {
            request: req.clone(),
            source_cut: SourceCut {
                dataset_id: Uuid::nil(),
                activation_id: Uuid::nil(),
                epoch: 1,
                txid: None,
                seq: None,
            },
            source_snapshot_id: String::new(),
            rows: vec![],
        });
        assert_eq!(
            verify_with_covered_hours(&na, &req, &empty_proof, &[hour(10)]),
            Err(WindowConsistencyError::MissingCoveredHours)
        );
    }
}

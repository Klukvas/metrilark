//! The reserve evidence, closed v1 (`journal.reserve_generation`, ADR-0001
//! §4а): the promotion receipt of the local actor and the post-promotion
//! coverage certificate. SQL checks only the shape; the operator adapter
//! checks the acquisition before it builds this.

use metrilark_ingestion::budget_sampler::seed::MAX_FILE_BYTES;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::restore::core::promote_actor::PromotionReceipt;

/// How the processed highwater H of the parent was proven.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CertificateKind {
    MonotoneProcessed,
    Bootstrap,
}

/// The full post-promotion proof (H/S coverage, risk 2-18) as captured,
/// copied and read back outside PGDATA, plus the digest of the stored
/// promotion receipt. Bytes above the file cap are never a certificate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Certificate {
    pub receipt_id: Uuid,
    pub receipt_sha256: [u8; 32],
    pub coverage_id: Uuid,
    pub coverage_sha256: [u8; 32],
    pub coverage_bytes: u64,
    pub coverage_rows: u64,
    pub kind: CertificateKind,
    /// `closed_h` of H as xid8 text; `None` only for a bootstrap bottom.
    pub closed_h: Option<String>,
    /// The surviving prefix: both `None` for the bottom.
    pub surviving_txid: Option<String>,
    pub surviving_seq: Option<i64>,
}

impl Certificate {
    /// Within the cap the reserve accepts (`coverage_bytes` ≤ 256 MiB).
    pub fn within_cap(&self) -> bool {
        self.coverage_bytes <= MAX_FILE_BYTES
    }

    /// The pairings and bounds `reserve_generation` checks (migration
    /// 202611160002), checked before the reserve so a malformed proof is
    /// CLOSED here instead of an SQL refusal: only a bootstrap has no
    /// `closed_h`, the surviving txid and seq are both present or both
    /// absent (the bottom), xid8 values are decimal, rows fit a bigint.
    pub fn check_shape(&self) -> Result<(), &'static str> {
        let bootstrap = self.kind == CertificateKind::Bootstrap;
        if bootstrap != self.closed_h.is_none()
            || self.surviving_txid.is_some() != self.surviving_seq.is_some()
        {
            return Err("certificate_pairing");
        }
        let xid8 = |text: &String| {
            text.parse::<u64>()
                .is_ok_and(|value| value.to_string() == *text)
        };
        let bounded = self.closed_h.iter().chain(&self.surviving_txid).all(xid8)
            && i64::try_from(self.coverage_rows).is_ok();
        if !bounded {
            return Err("certificate_bound");
        }
        Ok(())
    }
}

/// The closed v1 object for `reserve_generation`.
pub fn reserve_evidence(promotion: &PromotionReceipt, certificate: &Certificate) -> Value {
    json!({
        "version": 1,
        "dataset_id": promotion.dataset.to_string(),
        "parent_activation_id": promotion.parent_activation.to_string(),
        "assignment_id": promotion.assignment.to_string(),
        "operation_id": promotion.operation.to_string(),
        "target_slot": promotion.slot.as_str(),
        "target_incarnation": promotion.target_incarnation.to_string(),
        "receipt_id": certificate.receipt_id.to_string(),
        "receipt_sha256": hex(&certificate.receipt_sha256),
        "system_identifier": promotion.system_identifier.to_string(),
        "parent_timeline": promotion.parent_timeline,
        "child_timeline": promotion.child_timeline,
        "fork_lsn": promotion.fork_lsn,
        "surviving_bottom": certificate.surviving_txid.is_none(),
        "surviving_txid": certificate.surviving_txid,
        "surviving_seq": certificate.surviving_seq,
        "coverage_id": certificate.coverage_id.to_string(),
        "coverage_sha256": hex(&certificate.coverage_sha256),
        "coverage_kind": "monotone_highwater_suffix",
        "closed_h": certificate.closed_h,
        "certificate_kind": match certificate.kind {
            CertificateKind::MonotoneProcessed => "monotone_processed",
            CertificateKind::Bootstrap => "bootstrap",
        },
        "coverage_bytes": certificate.coverage_bytes,
        "coverage_rows": certificate.coverage_rows,
    })
}

fn hex(bytes: &[u8; 32]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::super::fake::{certificate, id};
    use super::{Certificate, CertificateKind, MAX_FILE_BYTES, reserve_evidence};
    use crate::restore::core::host_record::Slot;
    use crate::restore::core::promote_actor::PromotionReceipt;

    /// The keys `reserve_generation` accepts, in its own order
    /// (migration 202611160002, closed v1).
    const CLOSED_V1: [&str; 23] = [
        "assignment_id",
        "certificate_kind",
        "child_timeline",
        "closed_h",
        "coverage_bytes",
        "coverage_id",
        "coverage_kind",
        "coverage_rows",
        "coverage_sha256",
        "dataset_id",
        "fork_lsn",
        "operation_id",
        "parent_activation_id",
        "parent_timeline",
        "receipt_id",
        "receipt_sha256",
        "surviving_bottom",
        "surviving_seq",
        "surviving_txid",
        "system_identifier",
        "target_incarnation",
        "target_slot",
        "version",
    ];

    fn promotion() -> PromotionReceipt {
        PromotionReceipt {
            operation: id(50),
            assignment: id(40),
            dataset: id(1),
            parent_generation: 3,
            parent_activation: id(30),
            slot: Slot::B,
            target_incarnation: id(21),
            system_identifier: 7_300_000_000_000_000_001,
            parent_timeline: 1,
            child_timeline: 2,
            fork_lsn: "0/3000060".into(),
        }
    }

    #[test]
    fn the_evidence_has_exactly_the_closed_v1_keys() {
        let evidence = reserve_evidence(&promotion(), &certificate(1024));
        let mut keys: Vec<&str> = evidence
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, CLOSED_V1);
        assert_eq!(evidence["target_slot"], "slot_b");
        assert_eq!(evidence["system_identifier"], "7300000000000000001");
        assert_eq!(evidence["receipt_sha256"], "cd".repeat(32));
        assert_eq!(evidence["surviving_bottom"], false);
        assert!(evidence.to_string().len() <= 4096);
    }

    #[test]
    fn the_cap_is_the_reserve_bound_in_bytes() {
        assert!(certificate(MAX_FILE_BYTES).within_cap());
        assert!(!certificate(MAX_FILE_BYTES + 1).within_cap());
    }

    /// The pairings `reserve_generation` refuses are CLOSED before it.
    #[test]
    fn a_certificate_out_of_pairing_never_reaches_the_reserve() {
        let good = certificate(1024);
        assert_eq!(good.check_shape(), Ok(()));
        let bottom = Certificate {
            surviving_txid: None,
            surviving_seq: None,
            ..good.clone()
        };
        assert_eq!(bottom.check_shape(), Ok(()));
        let bootstrap = Certificate {
            kind: CertificateKind::Bootstrap,
            closed_h: None,
            ..bottom.clone()
        };
        assert_eq!(bootstrap.check_shape(), Ok(()));
        for (label, broken, code) in [
            (
                "bootstrap with closed_h",
                Certificate {
                    kind: CertificateKind::Bootstrap,
                    ..good.clone()
                },
                "certificate_pairing",
            ),
            (
                "processed without closed_h",
                Certificate {
                    closed_h: None,
                    ..good.clone()
                },
                "certificate_pairing",
            ),
            (
                "txid without seq",
                Certificate {
                    surviving_seq: None,
                    ..good.clone()
                },
                "certificate_pairing",
            ),
            (
                "seq without txid",
                Certificate {
                    surviving_txid: None,
                    ..good.clone()
                },
                "certificate_pairing",
            ),
            (
                "rows past bigint",
                Certificate {
                    coverage_rows: u64::MAX,
                    ..good.clone()
                },
                "certificate_bound",
            ),
            (
                "xid8 not decimal",
                Certificate {
                    closed_h: Some("01200".into()),
                    ..good.clone()
                },
                "certificate_bound",
            ),
        ] {
            assert_eq!(broken.check_shape(), Err(code), "{label}");
        }
    }
}

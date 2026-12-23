//! R7 fixes 1/3/4: the ordinary bound, the wide correction and the proof the
//! 7-argument helper receives.

use super::{
    ControlPlaneActuals, GapCorrection, GapError, GapKey, GapProof, GapSink, HeldCursor, Receipt,
    apply_corrections, correction_units, ordinary_until, plan_corrections, proof_document,
};
use chrono::{DateTime, Utc};
use metrilark_metering::{
    CoveredEvidence, HourlyEvidence, HourlyEvidenceRequest, HourlyRow, OrganizationScope,
    SourceCut, UnavailableEvidence, UnavailableReason,
};
use serde_json::{Value, json};
use uuid::Uuid;

fn at(text: &str) -> DateTime<Utc> {
    text.parse().expect("time")
}

fn id(value: u128) -> Uuid {
    Uuid::from_u128(value)
}

fn proof(scope: OrganizationScope) -> GapProof {
    GapProof {
        operation_id: id(70),
        ordinary_certificate_id: id(71),
        held: HeldCursor {
            dataset_id: id(1),
            activation_id: id(2),
            epoch: 1,
            txid: Some(150),
            seq: Some(150),
        },
        actuals: Receipt {
            id: id(72),
            sha256: [0xa1; 32],
        },
        source: Receipt {
            id: id(73),
            sha256: [0xb2; 32],
        },
        exposure: Receipt {
            id: id(74),
            sha256: [0xc3; 32],
        },
        scope,
        from_hour: at("2026-12-01T10:00:00Z"),
        to_hour: at("2026-12-01T16:00:00Z"),
        h0_hour: Some(at("2026-12-01T12:00:00Z")),
    }
}

fn row(organization: u128, hour: &str, billable: i64) -> HourlyRow {
    HourlyRow {
        organization_id: id(organization),
        project_id: id(organization + 10),
        env_kind: "production".into(),
        source_class: "public_browser".into(),
        hour_utc: at(hour),
        billable,
        diagnostic: 0,
    }
}

fn key(organization: u128, hour: &str) -> GapKey {
    let row = row(organization, hour, 0);
    GapKey {
        organization_id: row.organization_id,
        project_id: row.project_id,
        env_kind: row.env_kind,
        source_class: row.source_class,
        hour_utc: row.hour_utc,
    }
}

fn evidence(proof: &GapProof, rows: Vec<HourlyRow>) -> HourlyEvidence {
    let request = HourlyEvidenceRequest {
        operation_id: proof.operation_id,
        dataset_id: id(1),
        activation_id: id(2),
        epoch: 1,
        from_hour: proof.from_hour,
        to_hour: proof.to_hour,
        organization_scope: proof.scope.clone(),
    };
    HourlyEvidence::Covered(CoveredEvidence {
        request,
        source_cut: SourceCut {
            dataset_id: id(1),
            activation_id: proof.held.activation_id,
            epoch: proof.held.epoch,
            txid: Some(300),
            seq: Some(300),
        },
        source_snapshot_id: "100:100:".into(),
        rows,
    })
}

#[test]
fn restore_r7_ordinary_bound_and_int64_vectors() {
    // P = 12:34, last sealed key 11:00 → ordinary_until 12:00 is valid.
    let sealed = Some(at("2026-12-01T11:00:00Z"));
    assert_eq!(
        ordinary_until(at("2026-12-01T12:34:00Z"), sealed),
        Ok(at("2026-12-01T12:00:00Z"))
    );
    // P = 13:xx would need ordinary_until 13:00 > sealed_until + 1h: unsupported.
    assert_eq!(
        ordinary_until(at("2026-12-01T13:05:00Z"), sealed),
        Err(GapError::NoCertificate)
    );
    // No sealed key at all: no certificate either.
    assert_eq!(
        ordinary_until(at("2026-12-01T12:34:00Z"), None),
        Err(GapError::NoCertificate)
    );
    // source 3, CP net −1 (manual negative), overlap 0 → correction 4.
    assert_eq!(correction_units(3, -1, 0), Ok(4));
    assert_eq!(correction_units(3, 5, 0), Ok(0));
    assert_eq!(correction_units(10, 4, 6), Ok(0));
    // Wide arithmetic: no wrap, no clamp to zero on overflow.
    assert_eq!(correction_units(i64::MAX, -1, 0), Err(GapError::Overflow));
    assert_eq!(correction_units(i64::MAX, 0, 0), Ok(i64::MAX));
    assert_eq!(correction_units(0, i64::MIN, 0), Err(GapError::Overflow));
    assert_eq!(correction_units(-1, 0, 0), Err(GapError::NegativeCount));
    assert_eq!(correction_units(1, 0, -1), Err(GapError::NegativeCount));
}

#[test]
fn corrections_start_at_the_ordinary_bound_and_follow_the_formula() {
    let all = proof(OrganizationScope::All);
    let rows = vec![
        row(1, "2026-12-01T11:00:00Z", 9),
        row(1, "2026-12-01T12:00:00Z", 3),
        row(2, "2026-12-01T12:00:00Z", 8),
        row(2, "2026-12-01T13:00:00Z", 2),
    ];
    let actuals = ControlPlaneActuals {
        net: [
            (key(1, "2026-12-01T12:00:00Z"), -1),
            (key(2, "2026-12-01T13:00:00Z"), 2),
        ]
        .into(),
        overlap: [(key(2, "2026-12-01T12:00:00Z"), 5)].into(),
    };
    let bound = at("2026-12-01T12:00:00Z");
    let planned = plan_corrections(&all, &evidence(&all, rows), &actuals, bound).expect("plan");
    // 11:00 is the ordinary certificate's; 13:00 of org 2 nets to zero.
    let summary: Vec<_> = planned
        .iter()
        .map(|c| {
            (
                c.key.organization_id,
                c.units,
                c.expected_cp_units,
                c.retained_overlap_units,
            )
        })
        .collect();
    assert_eq!(summary, [(id(1), 4, -1, 0), (id(2), 3, 0, 5)]);
}

#[test]
fn unavailable_foreign_or_misplaced_evidence_is_refused() {
    let all = proof(OrganizationScope::All);
    let bound = at("2026-12-01T10:00:00Z");
    let none = ControlPlaneActuals::default();
    let unavailable = HourlyEvidence::Unavailable(UnavailableEvidence {
        request: match evidence(&all, vec![]) {
            HourlyEvidence::Covered(covered) => covered.request,
            HourlyEvidence::Unavailable(other) => other.request,
        },
        reason: UnavailableReason::FoldedOnly,
    });
    assert_eq!(
        plan_corrections(&all, &unavailable, &none, bound),
        Err(GapError::EvidenceUnavailable(UnavailableReason::FoldedOnly))
    );
    // The evidence of another scope or interval is not this proof's source.
    let one = proof(OrganizationScope::One(id(1)));
    assert_eq!(
        plan_corrections(&one, &evidence(&all, vec![]), &none, bound),
        Err(GapError::Evidence("request_mismatch"))
    );
    let stray = evidence(&one, vec![row(2, "2026-12-01T12:00:00Z", 1)]);
    assert_eq!(
        plan_corrections(&one, &stray, &none, bound),
        Err(GapError::Evidence("organization_scope"))
    );
    // Overlap belongs to h0 only.
    let late = ControlPlaneActuals {
        overlap: [(key(1, "2026-12-01T13:00:00Z"), 1)].into(),
        ..ControlPlaneActuals::default()
    };
    let rows = evidence(&all, vec![row(1, "2026-12-01T13:00:00Z", 5)]);
    assert_eq!(
        plan_corrections(&all, &rows, &late, bound),
        Err(GapError::OverlapOutsideH0)
    );
}

fn correction() -> GapCorrection {
    GapCorrection {
        key: key(1, "2026-12-01T12:00:00Z"),
        units: 4,
        expected_cp_units: -1,
        source_units: 3,
        retained_overlap_units: 0,
    }
}

#[test]
fn the_proof_names_every_field_the_helper_hashes() {
    let one = proof(OrganizationScope::One(id(1)));
    let document = proof_document(&one, &correction()).expect("proof");
    assert_eq!(document["organization_scope"], json!("one"));
    assert_eq!(document["organization_id"], json!(id(1)));
    assert_eq!(document["actuals_sha256"], json!("a1".repeat(32)));
    assert_eq!(
        (
            document["expected_cp_units"].clone(),
            document["source_units"].clone()
        ),
        (json!(-1), json!(3))
    );
    assert_eq!(document["held_txid"], json!(150));
    assert_eq!(document["from_hour"], json!("2026-12-01T10:00:00Z"));
    let all = proof(OrganizationScope::All);
    let open = proof_document(&all, &correction()).expect("all");
    assert_eq!(
        (
            open["organization_scope"].clone(),
            open["organization_id"].clone()
        ),
        (json!("all"), Value::Null)
    );
    // Deterministic: a retry hashes to the same stored input digest.
    assert_eq!(proof_document(&all, &correction()), Ok(open));
}

#[derive(Default)]
struct Recorder {
    calls: Vec<(GapKey, i64, Value)>,
}

impl GapSink for Recorder {
    async fn restore_gap(
        &mut self,
        correction: &GapCorrection,
        proof: &Value,
    ) -> Result<Uuid, GapError> {
        self.calls
            .push((correction.key.clone(), correction.units, proof.clone()));
        Ok(id(900 + self.calls.len() as u128))
    }
}

#[tokio::test]
async fn every_correction_is_dispatched_with_its_own_proof() {
    let all = proof(OrganizationScope::All);
    let mut sink = Recorder::default();
    let second = GapCorrection {
        key: key(2, "2026-12-01T12:00:00Z"),
        units: 3,
        expected_cp_units: 0,
        source_units: 8,
        retained_overlap_units: 5,
    };
    let ids = apply_corrections(&mut sink, &all, &[correction(), second])
        .await
        .expect("apply");
    assert_eq!(ids, [id(901), id(902)]);
    assert_eq!(sink.calls[1].2["retained_overlap_units"], json!(5));
    assert_eq!(sink.calls[0].1, 4);
}

fn snapshot(p: &GapProof) -> CoveredEvidence {
    let HourlyEvidence::Covered(c) = evidence(p, vec![row(1, "2026-12-01T12:00:00Z", 3)]) else {
        unreachable!()
    };
    c
}

#[test]
fn reject_other_operation_wrong_origin_invalid_position_and_malformed_rows() {
    let p = proof(OrganizationScope::One(id(1)));
    for index in 0..16 {
        let mut c = snapshot(&p);
        match index {
            0 => c.request.operation_id = id(71),
            1 => c.request.activation_id = id(3),
            2 => {
                c.source_cut.activation_id = id(3);
                c.source_cut.epoch = 2;
            }
            3 => c.source_cut.seq = None,
            4 => c.source_cut.txid = Some(u64::MAX),
            5 => c.source_cut.seq = Some(0),
            6 => {
                c.source_cut.seq = None;
                c.source_cut.txid = None;
            }
            7 => c.source_snapshot_id = " ".into(),
            8 => c.rows[0].hour_utc = p.to_hour,
            9 => c.rows[0].hour_utc = p.from_hour + chrono::Duration::minutes(1),
            10 => c.rows[0].env_kind = "dev".into(),
            11 => c.rows[0].source_class = "server".into(),
            12 => c.rows[0].project_id = Uuid::nil(),
            13 => c.rows[0].diagnostic = -1,
            14 => c.rows.push(c.rows[0].clone()),
            _ => {
                c.rows[0].hour_utc = p.from_hour;
                c.rows[0].billable = -1;
            }
        }
        assert!(
            plan_corrections(
                &p,
                &HourlyEvidence::Covered(c),
                &ControlPlaneActuals::default(),
                p.h0_hour.unwrap()
            )
            .is_err(),
            "case {index}"
        );
    }
    let mut empty = snapshot(&p);
    empty.source_cut.txid = None;
    empty.source_cut.seq = None;
    empty.rows.clear();
    assert_eq!(
        plan_corrections(
            &p,
            &HourlyEvidence::Covered(empty),
            &ControlPlaneActuals::default(),
            p.from_hour
        ),
        Ok(vec![])
    );
}

#[test]
fn overlap_needs_the_exact_hour_key_and_enough_covered_units() {
    let p = proof(OrganizationScope::All);
    let source = HourlyEvidence::Covered(snapshot(&p));
    for (org, n, h0) in [
        (1, 1, None),
        (1, 4, p.h0_hour),
        (1, -1, p.h0_hour),
        (2, 1, p.h0_hour),
    ] {
        let cp = ControlPlaneActuals {
            overlap: [(key(org, "2026-12-01T12:00:00Z"), n)].into(),
            ..Default::default()
        };
        assert!(
            plan_corrections(
                &GapProof {
                    h0_hour: h0,
                    ..p.clone()
                },
                &source,
                &cp,
                p.from_hour
            )
            .is_err()
        );
    }
    let one = proof(OrganizationScope::One(id(1)));
    let cp = ControlPlaneActuals {
        net: [(key(2, "2026-12-01T12:00:00Z"), 1)].into(),
        ..Default::default()
    };
    assert_eq!(
        plan_corrections(
            &one,
            &HourlyEvidence::Covered(snapshot(&one)),
            &cp,
            one.from_hour
        ),
        Err(GapError::Evidence("organization_scope"))
    );
}

#[tokio::test]
async fn invalid_second_adjustment_or_bad_receipt_stops_before_writing() {
    let p = proof(OrganizationScope::All);
    let mut sink = Recorder::default();
    for index in 0..10 {
        let mut bad = p.clone();
        let mut second = correction();
        second.key.organization_id = id(2);
        match index {
            0 => second = correction(),
            1 => second.units = 3,
            2 => second.units = 0,
            3 => second.key.hour_utc = bad.to_hour,
            4 => bad.source.id = Uuid::nil(),
            5 => bad.actuals.sha256 = [0; 32],
            6 => bad.held.txid = None,
            7 => bad.held.txid = Some(-2),
            8 => bad.exposure.id = Uuid::nil(),
            _ => {
                second.retained_overlap_units = 1;
                second.units = 3;
                bad.h0_hour = None;
            }
        }
        assert!(
            apply_corrections(&mut sink, &bad, &[correction(), second])
                .await
                .is_err()
        );
        assert!(sink.calls.is_empty());
    }
}

#[tokio::test]
async fn replay_uses_only_the_held_scoped_snapshot() {
    let mut p = proof(OrganizationScope::All);
    let c = snapshot(&p);
    p.source.sha256 = super::source_sha256(&c);
    let mut sink = Recorder::default();
    let cp = ControlPlaneActuals::default();
    p.actuals.sha256 = super::actuals_sha256(&p, &cp, p.from_hour);
    for index in 0..4 {
        let mut changed = c.clone();
        let mut other = p.clone();
        match index {
            0 => changed.source_snapshot_id.push('1'),
            1 => changed.rows[0].billable += 1,
            2 => changed.source_cut.seq = Some(301),
            _ => {
                other.operation_id = id(76);
                changed.request.operation_id = other.operation_id;
            }
        }
        assert_eq!(
            super::restore_gaps(
                &HourlyEvidence::Covered(changed),
                &mut sink,
                &other,
                &cp,
                p.from_hour
            )
            .await,
            Err(GapError::Evidence("source_digest"))
        );
        assert!(sink.calls.is_empty());
    }
    for i in 0..4 {
        let mut changed = cp.clone();
        let mut other = p.clone();
        match i {
            0 => {
                changed.net.insert(correction().key, 3);
            }
            1 => {
                changed.overlap.insert(correction().key, 3);
            }
            2 => other.exposure.sha256 = [5; 32],
            _ => other.h0_hour = None,
        }
        assert_eq!(
            super::restore_gaps(
                &HourlyEvidence::Covered(c.clone()),
                &mut sink,
                &other,
                &changed,
                p.from_hour
            )
            .await,
            Err(GapError::Evidence("actuals_digest"))
        );
        assert!(sink.calls.is_empty());
    }
    for _ in 0..2 {
        super::restore_gaps(
            &HourlyEvidence::Covered(c.clone()),
            &mut sink,
            &p,
            &cp,
            p.from_hour,
        )
        .await
        .unwrap();
    }
    assert_eq!(sink.calls.len(), 2);
    assert_eq!(sink.calls[0], sink.calls[1]);
}

#[test]
fn cp_only_negative_key_is_included_and_after_h0_is_reserved_for_replay() {
    let mut p = proof(OrganizationScope::All);
    let hour = "2026-12-01T12:00:00Z";
    let next = "2026-12-01T13:00:00Z";
    let cp = ControlPlaneActuals {
        net: [(key(1, hour), -1), (key(2, next), -1)].into(),
        ..Default::default()
    };
    let c = evidence(&p, vec![row(3, next, 9)]);
    let corrections = plan_corrections(&p, &c, &cp, at(hour)).unwrap();
    assert_eq!(
        corrections,
        vec![GapCorrection {
            source_units: 0,
            units: 1,
            ..correction()
        }]
    );
    let late = GapCorrection {
        key: key(2, next),
        ..correction()
    };
    assert_eq!(
        proof_document(&p, &late),
        Err(GapError::Evidence("after_h0"))
    );
    p.h0_hour = Some(p.to_hour);
    assert_eq!(
        plan_corrections(&p, &c, &cp, at(hour)),
        Err(GapError::Evidence("invalid_interval"))
    );
}

//! R6 vectors (stage-4 «Векторы R2–R7», row R6): the ordinary lower bound
//! and the CP side of the gap.

use super::{
    ActualRow, ActualsKind, ActualsRefused, BoundRefused, CertificateSource, ConsumerActuals,
    OrdinaryCertificate, ordinary_lower_bound, seed_gap_actuals,
};
use crate::restore::core::adjudication::Position;
use crate::restore::cp_restore::ledger::gap::{
    GapKey, GapProof, HeldCursor, Receipt, evidence_request, plan_corrections,
};
use chrono::{DateTime, TimeZone, Utc};
use metrilark_metering::{
    CoveredEvidence, HourlyEvidence, HourlyRow, OrganizationScope, OriginIdentity, SourceCut,
};
use std::collections::BTreeMap;
use uuid::Uuid;

const ORG_A: Uuid = Uuid::from_u128(0xa);
const ORG_B: Uuid = Uuid::from_u128(0xb);
const PROJECT: Uuid = Uuid::from_u128(0x10);
const OPERATION: Uuid = Uuid::from_u128(0x77);

fn at(hour: u32, minute: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 4, 2, hour, minute, 0).unwrap()
}

fn certificate() -> OrdinaryCertificate {
    OrdinaryCertificate {
        certificate_id: Uuid::from_u128(7),
        source: CertificateSource::NormalProducer,
        acquired_before_restore: true,
        origin: OriginIdentity {
            dataset_id: Uuid::from_u128(1),
            activation_id: Uuid::from_u128(2),
            epoch: 1,
        },
        cursor: Position { txid: 90, seq: 1 },
        processed_until: at(12, 34),
        sealed_until: Some(at(11, 0)),
        ordinary_until: at(12, 0),
        floor_p: at(12, 0),
        continuity_id: Uuid::from_u128(9),
    }
}

fn key(organization_id: Uuid, hour: u32) -> GapKey {
    GapKey {
        organization_id,
        project_id: PROJECT,
        env_kind: "production".into(),
        source_class: "trusted_server".into(),
        hour_utc: at(hour, 0),
    }
}

fn row(key: GapKey, open: i64, sealed: i64) -> ActualRow {
    ActualRow {
        key,
        open,
        sealed,
        late: 0,
        correction: 0,
        credits: 0,
    }
}

fn actuals(scope: OrganizationScope, rows: Vec<ActualRow>) -> ConsumerActuals {
    ConsumerActuals {
        kind: ActualsKind::SeedGapActuals,
        operation_id: OPERATION,
        scope,
        rows,
        tombstones: BTreeMap::new(),
    }
}

#[test]
fn restore_r6_vectors() {
    the_normal_producer_certificate_gives_the_bound();
    archive_unknown_bootstrap_and_late_close();
    an_unsealed_actual_is_subtracted();
    an_a_b_swap_is_corrected_per_key();
    the_scope_is_bound_exactly();
    a_tombstone_is_booked_under_the_journal_project();
    kinds_operations_and_overflow();
}

/// P 12:34 or exactly 12:00 with last sealed key 11:00 → B 12:00; 13:00 is
/// not a bound that position supports.
fn the_normal_producer_certificate_gives_the_bound() {
    let bound = ordinary_lower_bound(Some(&certificate()), &[]).unwrap();
    assert_eq!(
        (bound.certificate_id, bound.ordinary_until),
        (Uuid::from_u128(7), at(12, 0))
    );
    let on_the_hour = OrdinaryCertificate {
        processed_until: at(12, 0),
        ..certificate()
    };
    assert!(ordinary_lower_bound(Some(&on_the_hour), &[]).is_ok());
    let thirteen = OrdinaryCertificate {
        processed_until: at(13, 5),
        ordinary_until: at(13, 0),
        ..certificate()
    };
    assert_eq!(
        ordinary_lower_bound(Some(&thirteen), &[]),
        Err(BoundRefused::UnsupportedBound)
    );
    let claimed = OrdinaryCertificate {
        ordinary_until: at(13, 0),
        ..certificate()
    };
    assert_eq!(
        ordinary_lower_bound(Some(&claimed), &[]),
        Err(BoundRefused::UnsupportedBound)
    );
}

fn archive_unknown_bootstrap_and_late_close() {
    assert_eq!(
        ordinary_lower_bound(None, &[]),
        Err(BoundRefused::NoCertificate)
    );
    for (source, refused) in [
        (CertificateSource::ArchiveSealed, BoundRefused::ArchiveOnly),
        (CertificateSource::Bootstrap, BoundRefused::Bootstrap),
    ] {
        let certificate = OrdinaryCertificate {
            source,
            ..certificate()
        };
        assert_eq!(ordinary_lower_bound(Some(&certificate), &[]), Err(refused));
    }
    let after = OrdinaryCertificate {
        acquired_before_restore: false,
        ..certificate()
    };
    assert_eq!(
        ordinary_lower_bound(Some(&after), &[]),
        Err(BoundRefused::AcquiredAfterRestore)
    );
    assert_eq!(
        ordinary_lower_bound(Some(&certificate()), &[at(11, 0)]),
        Err(BoundRefused::LateBelowBound)
    );
    assert!(ordinary_lower_bound(Some(&certificate()), &[at(12, 0)]).is_ok());
}

fn proof(scope: OrganizationScope) -> GapProof {
    let receipt = Receipt {
        id: Uuid::from_u128(3),
        sha256: [1; 32],
    };
    GapProof {
        operation_id: OPERATION,
        ordinary_certificate_id: Uuid::from_u128(7),
        held: HeldCursor {
            dataset_id: Uuid::from_u128(1),
            activation_id: Uuid::from_u128(2),
            epoch: 1,
            txid: Some(90),
            seq: Some(1),
        },
        actuals: receipt,
        source: receipt,
        exposure: receipt,
        scope,
        from_hour: at(12, 0),
        to_hour: at(16, 0),
        h0_hour: None,
    }
}

fn covered(proof: &GapProof, rows: &[(Uuid, u32, i64)]) -> HourlyEvidence {
    let rows = rows
        .iter()
        .map(|(organization_id, hour, billable)| {
            let key = key(*organization_id, *hour);
            HourlyRow {
                organization_id: key.organization_id,
                project_id: key.project_id,
                env_kind: key.env_kind,
                source_class: key.source_class,
                hour_utc: key.hour_utc,
                billable: *billable,
                diagnostic: 0,
            }
        })
        .collect();
    HourlyEvidence::Covered(CoveredEvidence {
        request: evidence_request(proof),
        source_cut: SourceCut {
            dataset_id: proof.held.dataset_id,
            activation_id: proof.held.activation_id,
            epoch: 1,
            txid: Some(120),
            seq: Some(1),
        },
        source_snapshot_id: "held".into(),
        rows,
    })
}

/// Source 5 against an unsealed actual of 1 → a correction of 4, not 5.
fn an_unsealed_actual_is_subtracted() {
    let proof = proof(OrganizationScope::All);
    let cp = actuals(OrganizationScope::All, vec![row(key(ORG_A, 13), 1, 0)]);
    let net = seed_gap_actuals(&cp, OPERATION, &OrganizationScope::All, BTreeMap::new()).unwrap();
    let corrections =
        plan_corrections(&proof, &covered(&proof, &[(ORG_A, 13, 5)]), &net, at(12, 0)).unwrap();
    assert_eq!(corrections.len(), 1);
    assert_eq!(
        (corrections[0].units, corrections[0].expected_cp_units),
        (4, 1)
    );
}

/// A had 3, B had 1, the CP has them swapped: A is corrected by 2, B by
/// nothing; the equal totals do not cancel.
fn an_a_b_swap_is_corrected_per_key() {
    let proof = proof(OrganizationScope::All);
    let cp = actuals(
        OrganizationScope::All,
        vec![row(key(ORG_A, 13), 0, 1), row(key(ORG_B, 13), 0, 3)],
    );
    let net = seed_gap_actuals(&cp, OPERATION, &OrganizationScope::All, BTreeMap::new()).unwrap();
    let evidence = covered(&proof, &[(ORG_A, 13, 3), (ORG_B, 13, 1)]);
    let corrections = plan_corrections(&proof, &evidence, &net, at(12, 0)).unwrap();
    let units: Vec<(Uuid, i64)> = corrections
        .iter()
        .map(|correction| (correction.key.organization_id, correction.units))
        .collect();
    assert_eq!(units, [(ORG_A, 2)]);
}

/// An empty `One(B)` is not `All`; a non-empty A under `One(B)`, a wrong CP
/// scope and a retry with a changed scope are refused.
fn the_scope_is_bound_exactly() {
    let empty_b = actuals(OrganizationScope::One(ORG_B), vec![]);
    assert_eq!(
        seed_gap_actuals(
            &empty_b,
            OPERATION,
            &OrganizationScope::All,
            BTreeMap::new()
        ),
        Err(ActualsRefused::WrongScope)
    );
    let a_under_b = actuals(
        OrganizationScope::One(ORG_B),
        vec![row(key(ORG_A, 13), 0, 1)],
    );
    assert_eq!(
        seed_gap_actuals(
            &a_under_b,
            OPERATION,
            &OrganizationScope::One(ORG_B),
            BTreeMap::new()
        ),
        Err(ActualsRefused::RowOutsideScope)
    );
    let only_a = actuals(
        OrganizationScope::One(ORG_A),
        vec![row(key(ORG_A, 13), 0, 1)],
    );
    let scope_a = OrganizationScope::One(ORG_A);
    assert!(seed_gap_actuals(&only_a, OPERATION, &scope_a, BTreeMap::new()).is_ok());
    for changed in [OrganizationScope::All, OrganizationScope::One(ORG_B)] {
        assert_eq!(
            seed_gap_actuals(&only_a, OPERATION, &changed, BTreeMap::new()),
            Err(ActualsRefused::WrongScope)
        );
    }
}

fn a_tombstone_is_booked_under_the_journal_project() {
    let tombstone = Uuid::from_u128(0xdead);
    let mut booked = actuals(
        OrganizationScope::All,
        vec![row(
            GapKey {
                project_id: tombstone,
                ..key(ORG_A, 13)
            },
            0,
            2,
        )],
    );
    booked.tombstones.insert(tombstone, PROJECT);
    let net = seed_gap_actuals(&booked, OPERATION, &OrganizationScope::All, BTreeMap::new());
    assert_eq!(net.unwrap().net.get(&key(ORG_A, 13)), Some(&2));
}

fn kinds_operations_and_overflow() {
    let verification = ConsumerActuals {
        kind: ActualsKind::SeedVerification,
        ..actuals(OrganizationScope::All, vec![])
    };
    assert_eq!(
        seed_gap_actuals(
            &verification,
            OPERATION,
            &OrganizationScope::All,
            BTreeMap::new()
        ),
        Err(ActualsRefused::WrongKind)
    );
    let all = OrganizationScope::All;
    let empty = actuals(OrganizationScope::All, vec![]);
    assert_eq!(
        seed_gap_actuals(&empty, Uuid::from_u128(0x78), &all, BTreeMap::new()),
        Err(ActualsRefused::OtherOperation)
    );
    let manual = actuals(
        OrganizationScope::All,
        vec![ActualRow {
            correction: -1,
            ..row(key(ORG_A, 13), 0, 0)
        }],
    );
    let net = seed_gap_actuals(&manual, OPERATION, &all, BTreeMap::new()).unwrap();
    assert_eq!(net.net.get(&key(ORG_A, 13)), Some(&-1));
    let huge = actuals(
        OrganizationScope::All,
        vec![row(key(ORG_A, 13), i64::MAX, 1)],
    );
    assert_eq!(
        seed_gap_actuals(&huge, OPERATION, &all, BTreeMap::new()),
        Err(ActualsRefused::Overflow)
    );
}

#[test]
fn a_window_credit_or_a_negative_accepted_count_cannot_change_a_gap() {
    let scope = OrganizationScope::All;
    for change in 0..5 {
        let mut line = row(key(ORG_A, 13), 1, 0);
        match change {
            0 => line.credits = 1,
            1 => line.credits = -1,
            2 => line.open = -1,
            3 => line.late = -1,
            _ => line.sealed = -1,
        }
        let cp = actuals(scope.clone(), vec![line]);
        assert_eq!(
            seed_gap_actuals(&cp, OPERATION, &scope, BTreeMap::new()),
            Err(ActualsRefused::InvalidCounts)
        );
    }
    let scope = OrganizationScope::One(ORG_A);
    let empty = actuals(scope.clone(), vec![]);
    assert_eq!(
        seed_gap_actuals(&empty, OPERATION, &scope, [(key(ORG_B, 12), 1)].into()),
        Err(ActualsRefused::RowOutsideScope)
    );
}

#[test]
fn ordinary_requires_certified_identity_and_position() {
    for change in 0..8 {
        let mut c = certificate();
        match change {
            0 => c.certificate_id = Uuid::nil(),
            1 => c.continuity_id = Uuid::nil(),
            2 => c.origin.dataset_id = Uuid::nil(),
            3 => c.origin.activation_id = Uuid::nil(),
            4 => c.origin.epoch = 0,
            5 => c.cursor.txid = 0,
            6 => c.cursor.seq = (1_i64 << 40) + 1,
            _ => c.sealed_until = Some(at(11, 30)),
        }
        assert_eq!(
            ordinary_lower_bound(Some(&c), &[]),
            Err(BoundRefused::UnsupportedBound)
        );
    }
}

#[test]
fn certificate_cannot_exceed_its_own_floor() {
    let bad = OrdinaryCertificate {
        floor_p: at(11, 59),
        ..certificate()
    };
    assert_eq!(
        ordinary_lower_bound(Some(&bad), &[]),
        Err(BoundRefused::UnsupportedBound)
    );
}

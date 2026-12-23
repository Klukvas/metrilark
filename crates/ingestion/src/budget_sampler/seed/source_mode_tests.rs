use super::*;
use crate::budget_sampler::seed::{Envelope, Marker, Position, tests::operation};
use chrono::Duration;
use uuid::Uuid;

fn live() -> Operation {
    let mut op = operation();
    op.source.cp_cursor.position = Some(Position { txid: 20, seq: 10 });
    op.target = op.source.cp_cursor.origin;
    op
}

fn state(op: &Operation) -> sql::State {
    sql::State {
        cursor: Cursor {
            origin: op.target,
            position: Some(Position { txid: 150, seq: 75 }),
        },
        meta: op.target,
        active: true,
        operation_id: None,
        seeded_epoch: None,
        phase: None,
        marker: None,
    }
}

fn receipt(op: &Operation) -> Receipt {
    Receipt {
        receipt_id: Uuid::from_u128(31),
        envelope: Envelope {
            binding: op.binding(ArtifactKind::SeedSource),
            cursor: state(op).cursor,
            row_count: 2,
            byte_count: 512,
            sha256: [4; 32],
        },
    }
}

fn seal(op: &Operation) -> RecoverySeal {
    let origin = op.source.cp_cursor.origin;
    RecoverySeal {
        certificate_id: op.source.ordinary_certificate_id,
        certificate_sha256: [3; 32],
        dataset_id: origin.dataset_id,
        activation_id: origin.activation_id,
        epoch: origin.epoch,
        cursor: (20, 10),
        certificate_cursor: (20, 10),
        ordinary_until: op.scope.from_hour,
        processed_until: op.scope.from_hour,
        sealed_until: op.scope.from_hour,
        floor_p: op.scope.from_hour,
        continuity_id: Uuid::from_u128(45),
        snapshot_sha256: [5; 32],
    }
}

#[test]
fn first_live_requires_a_valid_ordinary_seal_and_never_authorizes_seed_writes() {
    let op = live();
    let seal = seal(&op);
    assert_eq!(op.capture_mode(Some(&seal)), Ok(SourceMode::Live));
    assert_eq!(op.capture_mode(None), Err(Closed::Provenance));
    assert_eq!(op.require_seed(), Err(Closed::Provenance));
    let mut promoted = op.clone();
    promoted.target = operation().target;
    assert_eq!(promoted.require_seed(), Ok(()));
    assert_eq!(promoted.capture_mode(None), Ok(SourceMode::Seed));
    assert_eq!(promoted.capture_mode(Some(&seal)), Ok(SourceMode::Seed));
    assert!(promoted.live_cursor(state(&op)).is_err());

    for change in 0..5 {
        let mut bad = seal.clone();
        match change {
            0 => bad.certificate_sha256 = [0; 32],
            1 => bad.snapshot_sha256 = [0; 32],
            2 => bad.cursor.0 += 1,
            3 => bad.activation_id = Uuid::from_u128(78),
            _ => bad.ordinary_until += Duration::hours(1),
        }
        assert!(op.capture_mode(Some(&bad)).is_err());
    }
}

#[test]
fn first_live_accepts_only_the_unseeded_all_organization_bootstrap() {
    let op = live();
    for change in 0..6 {
        let mut bad = op.clone();
        match change {
            0 => bad.scope.organization = OrganizationScope::One(Uuid::from_u128(33)),
            1 => bad.target.activation_id = Uuid::from_u128(55),
            2 => {
                bad.target.epoch = 2;
                bad.source.cp_cursor.origin = bad.target;
                bad.source.frozen_cut.origin = bad.target;
            }
            3 => bad.source.prior_input_body = Some(receipt(&op)),
            4 => bad.source.hourly_body = Some(receipt(&op)),
            _ => {
                bad.source.cp_cursor.origin.epoch = 2;
                bad.source.frozen_cut.origin.epoch = 2;
            }
        }
        assert!(bad.source_mode().is_err(), "case {change}");
        assert!(bad.require_seed().is_err());
    }
}

#[test]
fn first_live_capture_and_confirmation_reject_pending_or_changed_journals() {
    let op = live();
    let source = receipt(&op);
    assert_eq!(op.live_cursor(state(&op)), Ok(source.envelope.cursor));
    assert!(
        op.confirm_live_source(&source, state(&op))
            .unwrap()
            .is_none()
    );
    assert_eq!(op.live_window_reference(source.envelope.cursor), Ok(None));
    for change in 0..10 {
        let make_state = || {
            let mut s = state(&op);
            match change {
                0 => s.active = false,
                1 => s.meta.activation_id = Uuid::from_u128(90),
                2 => s.operation_id = Some(op.operation_id),
                3 => s.operation_id = Some(Uuid::from_u128(91)),
                4 => s.cursor.origin.epoch = 2,
                5 => s.phase = Some("held_old_source".into()),
                6 => s.seeded_epoch = Some(1),
                7 => {
                    s.cursor.position = Some(Position {
                        txid: 201,
                        seq: 101,
                    })
                }
                8 => s.phase = Some("final_staged".into()),
                _ => {
                    s.marker = Some(Marker {
                        operation_id: Uuid::from_u128(88),
                        target: op.target,
                        source_sha256: [1; 32],
                        input_sha256: [2; 32],
                        cut: s.cursor,
                        ledger_final_receipt_id: Uuid::from_u128(89),
                        verified: true,
                    })
                }
            }
            s
        };
        assert!(op.live_cursor(make_state()).is_err(), "capture {change}");
        assert!(
            op.confirm_live_source(&source, make_state()).is_err(),
            "confirm {change}"
        );
    }
}

#[test]
fn only_the_exact_observation_supplies_a_live_window() {
    let op = live();
    let cut = op.source.frozen_cut;
    let mut source = receipt(&op);
    source.envelope.cursor = cut;
    let mut exact = state(&op);
    exact.cursor = cut;
    let first = op.confirm_live_source(&source, exact).unwrap().unwrap();
    assert!(first.first_generation_at(cut));
    assert_eq!(
        op.live_window_reference(cut),
        Ok(Some(first.receipt_id().unwrap()))
    );
    assert_eq!(operation().live_window_reference(cut), Ok(None));
    assert!(op.confirm_live_source(&source, state(&op)).is_err());
}

#[test]
fn first_live_confirmation_requires_exact_cursor_and_source_identity() {
    let op = live();
    for change in 0..9 {
        let mut current = state(&op);
        let mut source = receipt(&op);
        match change {
            0 => current.cursor.position = None,
            1 => current.cursor.position = Some(Position { txid: 151, seq: 76 }),
            2 => current.cursor.position = Some(Position { txid: 149, seq: 74 }),
            3 => source.envelope.binding.kind = ArtifactKind::SeedOverlap,
            4 => source.envelope.binding.operation_id = Uuid::new_v4(),
            5 => source.receipt_id = Uuid::nil(),
            6 => source.envelope.sha256 = [0; 32],
            7 => source.envelope.row_count = 0,
            _ => source.envelope.byte_count = super::super::MAX_FILE_BYTES + 1,
        }
        assert!(
            op.confirm_live_source(&source, current).is_err(),
            "case {change}"
        );
    }
}

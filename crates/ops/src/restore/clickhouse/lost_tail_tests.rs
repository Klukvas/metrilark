use super::*;
use metrilark_metering::restore_position::{ProofCapture, SuffixCoverage};
use metrilark_processing::{FrozenCutView, RestoreOrigin};
use uuid::Uuid;

fn pos(n: u64) -> JournalPos {
    JournalPos::new(n, n as i64)
}

fn cut(certified: u64, suffix: &[u64]) -> VerifiedCut {
    let origin = |n| RestoreOrigin {
        dataset_id: Uuid::from_u128(1),
        activation_id: Uuid::from_u128(n),
    };
    VerifiedCut::verify(
        FrozenCutView {
            parent: origin(2),
            child: origin(3),
            certified: pos(certified),
            suffix: suffix.iter().copied().map(pos).collect(),
        },
        SuffixCoverage::Complete,
        ProofCapture::Complete {
            body_bytes: 64,
            rows: suffix.len() as u64,
        },
    )
    .expect("verified cut")
}

fn proven(highwater: u64) -> TailProof {
    TailProof {
        highwater: pos(highwater),
        origin_verified: true,
        no_pruning: true,
    }
}

#[test]
fn restore_lost_tail_deletes_only_above_c_outside_s() {
    // C = 90, S = {110}: 80 (journal row may be gone) and 110 stay; 100 and
    // 150 are the lost tail.
    let plan = plan_lost_tail(
        &cut(90, &[110]),
        &proven(90),
        &[pos(80), pos(100), pos(110), pos(150)],
    );
    assert_eq!(
        plan.expect("proven"),
        TailPlan::Delete(vec![pos(100), pos(150)])
    );
}

#[test]
fn restore_lost_tail_without_a_proof_keeps_raw() {
    let rows = [pos(100)];
    let c = cut(90, &[110]);
    for (proof, why) in [
        (proven(80), "highwater below C"),
        (
            TailProof {
                origin_verified: false,
                ..proven(90)
            },
            "origin",
        ),
        (
            TailProof {
                no_pruning: false,
                ..proven(90)
            },
            "pruning",
        ),
    ] {
        assert!(
            matches!(
                plan_lost_tail(&c, &proof, &rows),
                Err(ChRestoreError::LostTailUnproven(_))
            ),
            "{why}"
        );
    }
    // Nothing above C outside S: no proof needed, nothing deleted.
    assert_eq!(
        plan_lost_tail(&c, &proven(80), &[pos(80), pos(110)]).expect("kept"),
        TailPlan::Nothing
    );
}

#[test]
fn restore_lost_tail_band_is_the_parent_epoch() {
    assert_eq!(epoch_seq_band(1), (1, 1 << 40));
    assert_eq!(epoch_seq_band(2), ((1 << 40) + 1, 2 * (1 << 40)));
}

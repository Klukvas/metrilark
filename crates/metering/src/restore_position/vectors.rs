//! Shared vectors of the restore-position core (4-07 card, rows «Шов 0-37»,
//! «Checkpoint restore», R2, R3). The worker and the restore entrypoint
//! re-export this code, so these vectors cover all three.

use super::*;

fn origin(dataset: u128, activation: u128) -> RestoreOrigin {
    RestoreOrigin {
        dataset_id: Uuid::from_u128(dataset),
        activation_id: Uuid::from_u128(activation),
    }
}

fn pos(n: u64) -> JournalPos {
    JournalPos::new(n, i64::try_from(n).expect("small"))
}

fn cut(certified: u64, suffix: &[u64]) -> FrozenCutView {
    FrozenCutView {
        parent: origin(1, 1),
        child: origin(1, 2),
        certified: pos(certified),
        suffix: suffix.iter().copied().map(pos).collect(),
    }
}

fn complete(rows: usize) -> ProofCapture {
    ProofCapture::Complete {
        body_bytes: 4096,
        rows: u64::try_from(rows).expect("rows"),
    }
}

fn verified(certified: u64, suffix: &[u64]) -> VerifiedCut {
    VerifiedCut::verify(
        cut(certified, suffix),
        SuffixCoverage::Complete,
        complete(suffix.len()),
    )
    .expect("verified cut")
}

fn cursor(at: Option<u64>, accepted_at_present: bool) -> ConsumerCursor {
    ConsumerCursor {
        origin: origin(1, 1),
        position: at.map(pos),
        accepted_at_present,
    }
}

fn rebased(at: u64, cut: &FrozenCutView) -> Option<JournalPos> {
    rebase_position(&cursor(Some(at), true), cut)
        .expect("rebase")
        .position
}

#[test]
fn restore_rebase_seam_vectors() {
    let c90 = cut(90, &[110]);
    // C90/S110: p150 lost → 110; p105 → 90; p < C unchanged.
    assert_eq!(rebased(150, &c90), Some(pos(110)));
    assert_eq!(rebased(105, &c90), Some(pos(90)));
    assert_eq!(rebased(80, &c90), Some(pos(80)));
    // A new 120 in S survives a lost 150 elsewhere.
    assert_eq!(rebased(150, &cut(90, &[110, 120])), Some(pos(120)));
    assert_eq!(
        rebase_position(&cursor(Some(150), true), &c90)
            .expect("child")
            .origin,
        origin(1, 2)
    );
    // Negative: no forced advance of p < C, no clamp to C.
    refuse_forced_advance_below_c(&cursor(Some(80), true), &c90).expect("p<C kept");
    assert_ne!(
        rebased(150, &c90),
        Some(pos(90)),
        "clamp C would double the ledger"
    );
    seam_cut_refusals(&c90);
    seam_frontier_and_floor();
}

/// Proof cap, no space, coverage, suffix shape and dataset of a cut.
fn seam_cut_refusals(c90: &FrozenCutView) {
    // Proof cap, no space, truncated body, row count → CLOSED.
    for proof in [
        ProofCapture::NoSpace,
        ProofCapture::Truncated,
        ProofCapture::Complete {
            body_bytes: MAX_PROOF_BODY_BYTES + 1,
            rows: 1,
        },
        ProofCapture::Complete {
            body_bytes: 10,
            rows: 2,
        },
    ] {
        let refused = VerifiedCut::verify(c90.clone(), SuffixCoverage::Complete, proof);
        assert_eq!(refused, Err(RestorePositionError::ProofClosed), "{proof:?}");
    }
    // Unknown or mixed coverage, unsorted or non-suffix S, foreign dataset.
    for coverage in [SuffixCoverage::Unknown, SuffixCoverage::Mixed] {
        let refused = VerifiedCut::verify(c90.clone(), coverage, complete(1));
        assert_eq!(refused, Err(RestorePositionError::CoverageClosed));
    }
    for suffix in [&[120, 110][..], &[90], &[80], &[110, 110]] {
        let refused = VerifiedCut::verify(
            cut(90, suffix),
            SuffixCoverage::Complete,
            complete(suffix.len()),
        );
        assert_eq!(
            refused,
            Err(RestorePositionError::SuffixInvalid),
            "{suffix:?}"
        );
    }
    let mut foreign = c90.clone();
    foreign.child = origin(2, 2);
    let refused = VerifiedCut::verify(foreign, SuffixCoverage::Complete, complete(1));
    assert_eq!(refused, Err(RestorePositionError::OriginClosed));
}

fn seam_frontier_and_floor() {
    // Child next-xid frontier strictly above max(H.txid, S.txid).
    let cut = verified(90, &[110]);
    assert_eq!(
        cut.check_child_frontier(110),
        Err(RestorePositionError::ChildFrontierTooLow)
    );
    cut.check_child_frontier(111).expect("frontier above S");
    let empty = verified(90, &[]);
    assert_eq!(
        empty.check_child_frontier(90),
        Err(RestorePositionError::ChildFrontierTooLow)
    );
    // restore_floor without processed ancestry receipts is no certificate.
    assert_eq!(
        restore_floor_requires_processed_ancestry(false),
        Err(RestorePositionError::RestoreFloorNotCertificate)
    );
    restore_floor_requires_processed_ancestry(true).expect("with receipts");
}

#[test]
fn restore_checkpoint_rebase_vectors() {
    let c90 = cut(90, &[110, 120]);
    // CH and ledger normalize on their own, then the worker takes min.
    let (ch, ledger, worker) =
        normalize_then_worker_min(&cursor(Some(105), true), &cursor(Some(150), true), &c90)
            .expect("min");
    assert_eq!(
        (ch.position, ledger.position),
        (Some(pos(90)), Some(pos(120)))
    );
    assert_eq!(worker, Some(pos(90)));
    // A lost ledger tail at 150 does not cut the new 120 through min.
    let (_, _, worker) =
        normalize_then_worker_min(&cursor(Some(120), true), &cursor(Some(150), true), &c90)
            .expect("min");
    assert_eq!(worker, Some(pos(120)));
    // min of raw cursors is refused; a bottom consumer keeps the worker at bottom.
    assert_eq!(
        min_raw_before_normalization(&cursor(Some(150), true), &cursor(Some(105), true)),
        Err(RestorePositionError::MinBeforeNormalization)
    );
    let (_, _, worker) =
        normalize_then_worker_min(&cursor(None, true), &cursor(Some(150), true), &c90)
            .expect("bottom");
    assert_eq!(worker, None);
    // Known position without accepted_at: the first cycle skips time pruning.
    let kept = rebase_position(&cursor(Some(80), false), &c90).expect("kept");
    assert!(kept.skip_time_pruning);
    let moved = rebase_position(&cursor(Some(150), false), &c90).expect("moved");
    assert!(!moved.skip_time_pruning);
    // Unknown, foreign, sibling or child origin → STOP before any compare.
    for bad in [origin(9, 1), origin(1, 9), origin(1, 2)] {
        let source = ConsumerCursor {
            origin: bad,
            ..cursor(Some(150), true)
        };
        assert_eq!(
            rebase_position(&source, &c90),
            Err(RestorePositionError::OriginClosed)
        );
    }
    // The ledger mirror gets the child origin, the new epoch and the rebased position.
    let normalized = rebase_position(&cursor(Some(150), true), &c90).expect("rebase");
    let (mirror, position) = mirror_after_rebase(&normalized, 2);
    assert_eq!(
        (mirror.activation_id, mirror.epoch),
        (origin(1, 2).activation_id, 2)
    );
    assert_eq!(position, Some(pos(120).into()));
}

#[test]
fn restore_r2_identity_vectors() {
    let cut = verified(90, &[110]);
    // Mixed old100 / committed110: identity replay only with an exact
    // no-loss proof on every edge; a dead parent alone is no proof.
    identity_replay_allowed(
        &cut,
        &[EdgeExposure::ExactNoLoss, EdgeExposure::ExactNoLoss],
    )
    .expect("every edge proven");
    for edges in [
        &[EdgeExposure::DeadParentOnly][..],
        &[EdgeExposure::ExactNoLoss, EdgeExposure::Unknown],
        &[],
    ] {
        assert_eq!(
            identity_replay_allowed(&cut, edges),
            Err(RestorePositionError::ExposureUnproven)
        );
    }
    // H150 survives DROP100, restore J50 and CAS80.
    for observed in [100, 50, 80] {
        assert_eq!(
            monotone_highwater(pos(150), pos(observed)),
            Err(RestorePositionError::HighwaterRegressed)
        );
    }
    assert_eq!(monotone_highwater(pos(150), pos(150)), Ok(pos(150)));
    // Raw ≤ H survives even when retention dropped the journal row; 100 is
    // never taken for lost under H150.
    let h150 = verified(150, &[160]);
    assert_eq!(raw_fate(&h150, pos(100)), RawFate::Keep);
    assert_eq!(raw_fate(&cut, pos(110)), RawFate::Keep);
    assert_eq!(raw_fate(&cut, pos(100)), RawFate::LostTail);
    // received115 against a pre-promotion S → mismatch; the post-promotion S passes.
    assert_eq!(
        suffix_covers_received(&cut, &[pos(110), pos(115)]),
        Err(RestorePositionError::SuffixMismatch)
    );
    suffix_covers_received(&verified(90, &[110, 115]), &[pos(110), pos(115)]).expect("post S");
    suffix_covers_received(&cut, &[pos(80)]).expect("≤ C needs no S");
}

#[test]
fn restore_r3_purge_bound_vectors() {
    // Two forks H90 and H110 (S110 on the first): cleanup up to 90 only.
    let forks = [Some(pos(90)), Some(pos(110))];
    cleanup_allowed(&forks, pos(90)).expect("at the lowest H");
    cleanup_allowed(&forks, pos(50)).expect("below it");
    for refused in [110, 115, 91] {
        assert_eq!(
            cleanup_allowed(&forks, pos(refused)),
            Err(RestorePositionError::CleanupBeyondBound),
            "{refused}"
        );
    }
    // A bottom H on any fork, or no fork at all, allows nothing.
    for highwaters in [&[None, Some(pos(110))][..], &[None], &[]] {
        assert_eq!(
            cleanup_allowed(highwaters, pos(1)),
            Err(RestorePositionError::CleanupBeyondBound)
        );
    }
}

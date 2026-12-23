//! R7 parent adjudication vectors (stage-4 «Векторы R2–R7», row R7).

use super::{
    AncestryEdge, Closed, EdgeKind, ExposureState, ParentHighwater, Position, RecoverySuffix,
    adjudicate,
};
use crate::restore::core::ordinary::{
    CertificateSource, OrdinaryBound, OrdinaryCertificate, ordinary_lower_bound,
};
use chrono::{DateTime, TimeZone, Utc};
use metrilark_metering::OriginIdentity;
use uuid::Uuid;

fn at(day: u32, hour: u32, minute: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 4, day, hour, minute, 0).unwrap()
}

fn origin() -> OriginIdentity {
    OriginIdentity {
        dataset_id: Uuid::from_u128(1),
        activation_id: Uuid::from_u128(2),
        epoch: 1,
    }
}

fn position(txid: u64) -> Position {
    Position { txid, seq: 1 }
}

/// Minted by the normal producer at processed 12:34, last sealed key 11:00 → B = 12:00.
fn certificate() -> OrdinaryCertificate {
    OrdinaryCertificate {
        certificate_id: Uuid::from_u128(7),
        source: CertificateSource::NormalProducer,
        acquired_before_restore: true,
        origin: origin(),
        cursor: position(90),
        processed_until: at(2, 12, 34),
        sealed_until: Some(at(2, 11, 0)),
        ordinary_until: at(2, 12, 0),
        floor_p: at(2, 12, 0),
        continuity_id: Uuid::from_u128(9),
    }
}

fn bound() -> OrdinaryBound {
    ordinary_lower_bound(Some(&certificate()), &[]).expect("B = 12:00")
}

fn highwater() -> ParentHighwater {
    ParentHighwater {
        state: ExposureState::KnownClear,
        origin: origin(),
        covered_cut: Some(position(100)),
        qualified_floor_p: Some(at(2, 12, 0)),
        continuity_id: Some(Uuid::from_u128(9)),
    }
}

/// Three rows after the cut, the earliest at 12:30.
fn suffix() -> RecoverySuffix {
    RecoverySuffix {
        origin: origin(),
        after: Some(position(100)),
        cut: Some(position(103)),
        count: 3,
        min_accepted_at: Some(at(2, 12, 30)),
        all_hours: true,
    }
}

fn decide(
    highwater: &ParentHighwater,
    certificate: &OrdinaryCertificate,
    suffix: &RecoverySuffix,
    ancestry: &[AncestryEdge],
) -> Result<super::Adjudicated, Closed> {
    adjudicate(Some(highwater), certificate, bound(), suffix, ancestry)
}

fn edge(kind: EdgeKind, exact_no_loss_proof: bool) -> AncestryEdge {
    AncestryEdge {
        kind,
        exact_no_loss_proof,
    }
}

#[test]
fn restore_r7_parent_adjudication_vectors() {
    healthy_live_branch_is_trusted();
    clock_regression_below_the_old_bound_closes();
    below_the_new_floor_is_not_retroactive_poison();
    a_cp_snapshot_from_before_the_poison_does_not_clear_it();
    a_cp_commit_crash_leaves_the_certificate_behind_not_ahead();
    a_certificate_from_another_highwater_closes();
    init_clear_and_missing_highwater();
    the_suffix_must_be_full();
    a_fork_chain_needs_every_edge_proven();
    an_exact_retry_is_the_same_decision();
}

/// FIRST HEALTHY LIVE: normal producer, no fork, full coverage.
fn healthy_live_branch_is_trusted() {
    let decided = decide(&highwater(), &certificate(), &suffix(), &[]).expect("trusted");
    assert_eq!(decided.bound.ordinary_until, at(2, 12, 0));
    assert_eq!(
        (decided.suffix_count, decided.suffix_cut),
        (3, Some(position(103)))
    );
    let same_branch = [edge(EdgeKind::SameBranch, false)];
    assert!(decide(&highwater(), &certificate(), &suffix(), &same_branch).is_ok());
}

/// A row accepted at 11:59 committed after the old B=12:00: a scan
/// filtered to `[B, h0]` would miss it, the full suffix does not.
fn clock_regression_below_the_old_bound_closes() {
    let late = RecoverySuffix {
        min_accepted_at: Some(at(2, 11, 59)),
        ..suffix()
    };
    assert_eq!(
        decide(&highwater(), &certificate(), &late, &[]),
        Err(Closed::MinBelowFloor)
    );
    let filtered = RecoverySuffix {
        all_hours: false,
        ..suffix()
    };
    assert_eq!(
        decide(&highwater(), &certificate(), &filtered, &[]),
        Err(Closed::SuffixIncomplete)
    );
}

/// The producer judged the 12:30 row with the floor of its time (12:00); a
/// newer P of 13:00 does not poison it after the fact.
fn below_the_new_floor_is_not_retroactive_poison() {
    let new_p = at(2, 13, 0);
    let decided = decide(&highwater(), &certificate(), &suffix(), &[]).expect("old floor applies");
    assert!(decided.suffix_min < Some(new_p));
    assert_eq!(decided.floor_p, at(2, 12, 0));
}

/// The CP was snapshotted while H was clear; H was poisoned later, the
/// poisoning row expired and the CP was PITR-restored: H still decides.
fn a_cp_snapshot_from_before_the_poison_does_not_clear_it() {
    let poisoned = ParentHighwater {
        state: ExposureState::Poisoned,
        ..highwater()
    };
    let expired = RecoverySuffix {
        cut: None,
        count: 0,
        min_accepted_at: None,
        ..suffix()
    };
    assert_eq!(
        decide(&poisoned, &certificate(), &expired, &[]),
        Err(Closed::NotKnownClear(ExposureState::Poisoned))
    );
    assert_eq!(ExposureState::parse("poisoned"), ExposureState::Poisoned);
    assert_eq!(
        ExposureState::parse("known_clear"),
        ExposureState::KnownClear
    );
    assert_eq!(ExposureState::parse("garbage"), ExposureState::Unknown);
}

/// H commits before the CP accounting: after a CP crash H's floor is newer
/// than the certificate's, and B stays the certificate's.
fn a_cp_commit_crash_leaves_the_certificate_behind_not_ahead() {
    let advanced = ParentHighwater {
        qualified_floor_p: Some(at(2, 14, 0)),
        ..highwater()
    };
    let after_the_new_floor = RecoverySuffix {
        min_accepted_at: Some(at(2, 14, 10)),
        ..suffix()
    };
    let decided =
        decide(&advanced, &certificate(), &after_the_new_floor, &[]).expect("behind is fine");
    assert_eq!(decided.bound.ordinary_until, at(2, 12, 0));
    // H's floor now protects the unprocessed rows: 12:30 is below it.
    assert_eq!(
        decide(&advanced, &certificate(), &suffix(), &[]),
        Err(Closed::MinBelowFloor)
    );
}

/// A certificate ahead of H, of another continuity or above H's floor
/// cannot come from this H.
fn a_certificate_from_another_highwater_closes() {
    let advanced = ParentHighwater {
        qualified_floor_p: Some(at(2, 14, 0)),
        ..highwater()
    };
    let after_the_new_floor = RecoverySuffix {
        min_accepted_at: Some(at(2, 14, 10)),
        ..suffix()
    };
    let ahead = OrdinaryCertificate {
        floor_p: at(2, 15, 0),
        ..certificate()
    };
    assert_eq!(
        decide(&advanced, &ahead, &after_the_new_floor, &[]),
        Err(Closed::CertificateAheadOfHighwater)
    );
    let other = OrdinaryCertificate {
        continuity_id: Uuid::from_u128(10),
        ..certificate()
    };
    assert_eq!(
        decide(&highwater(), &other, &suffix(), &[]),
        Err(Closed::ContinuityMismatch)
    );
    let behind = ParentHighwater {
        qualified_floor_p: Some(at(2, 11, 0)),
        ..highwater()
    };
    assert_eq!(
        decide(&behind, &certificate(), &suffix(), &[]),
        Err(Closed::BoundAboveFloor)
    );
}

fn init_clear_and_missing_highwater() {
    let initialised = ParentHighwater {
        covered_cut: None,
        qualified_floor_p: None,
        continuity_id: None,
        ..highwater()
    };
    let from_bottom = RecoverySuffix {
        after: None,
        ..suffix()
    };
    assert_eq!(
        decide(&initialised, &certificate(), &from_bottom, &[]),
        Err(Closed::NoFloor)
    );
    assert_eq!(
        adjudicate(None, &certificate(), bound(), &suffix(), &[]),
        Err(Closed::HighwaterMissing)
    );
    let unknown = ParentHighwater {
        state: ExposureState::Unknown,
        ..highwater()
    };
    assert_eq!(
        decide(&unknown, &certificate(), &suffix(), &[]),
        Err(Closed::NotKnownClear(ExposureState::Unknown))
    );
}

/// The gap guard: the suffix starts at H's cut, its shape is consistent,
/// and it is on H's origin.
fn the_suffix_must_be_full() {
    let shifted = RecoverySuffix {
        after: Some(position(101)),
        ..suffix()
    };
    assert_eq!(
        decide(&highwater(), &certificate(), &shifted, &[]),
        Err(Closed::SuffixNotAtCut)
    );
    let counted_without_min = RecoverySuffix {
        min_accepted_at: None,
        ..suffix()
    };
    assert_eq!(
        decide(&highwater(), &certificate(), &counted_without_min, &[]),
        Err(Closed::SuffixShape)
    );
    let behind_the_cut = RecoverySuffix {
        cut: Some(position(99)),
        ..suffix()
    };
    assert_eq!(
        decide(&highwater(), &certificate(), &behind_the_cut, &[]),
        Err(Closed::SuffixShape)
    );
    let foreign = RecoverySuffix {
        origin: OriginIdentity {
            epoch: 2,
            ..origin()
        },
        ..suffix()
    };
    assert_eq!(
        decide(&highwater(), &certificate(), &foreign, &[]),
        Err(Closed::ForeignOrigin)
    );
}

/// ≥3 forks where one lost a row together with its H marker: the suffix
/// and H look clean, the unproved edge still closes.
fn a_fork_chain_needs_every_edge_proven() {
    let chain = [
        edge(EdgeKind::Fork, true),
        edge(EdgeKind::Fork, false),
        edge(EdgeKind::Fork, true),
    ];
    assert_eq!(
        decide(&highwater(), &certificate(), &suffix(), &chain),
        Err(Closed::UnprovedEdge(EdgeKind::Fork))
    );
    for kind in [EdgeKind::Rewind, EdgeKind::Jump, EdgeKind::DegradedLostTail] {
        assert_eq!(
            decide(
                &highwater(),
                &certificate(),
                &suffix(),
                &[edge(kind, false)]
            ),
            Err(Closed::UnprovedEdge(kind))
        );
    }
    let proven = [edge(EdgeKind::Fork, true); 3];
    assert!(decide(&highwater(), &certificate(), &suffix(), &proven).is_ok());
}

/// The same inputs give the same receipt; any input change gives another.
fn an_exact_retry_is_the_same_decision() {
    let first = decide(&highwater(), &certificate(), &suffix(), &[]).unwrap();
    let retry = decide(&highwater(), &certificate(), &suffix(), &[]).unwrap();
    assert_eq!(first, retry);
    assert_eq!(first.sha256_hex().len(), 64);
    let grown = RecoverySuffix {
        cut: Some(position(104)),
        count: 4,
        ..suffix()
    };
    let other = decide(&highwater(), &certificate(), &grown, &[]).unwrap();
    assert_ne!(first.sha256, other.sha256);
}

#[test]
fn a_bound_from_another_certificate_is_not_a_valid_lower_hour() {
    for changed in [
        OrdinaryBound {
            certificate_id: Uuid::new_v4(),
            ..bound()
        },
        OrdinaryBound {
            ordinary_until: at(2, 11, 0),
            ..bound()
        },
    ] {
        assert_eq!(
            adjudicate(Some(&highwater()), &certificate(), changed, &suffix(), &[]),
            Err(Closed::CertificateMismatch)
        );
    }
}

#[test]
fn malformed_covered_or_suffix_position_cannot_prove_no_loss() {
    for invalid in [
        position(0),
        position(u64::MAX),
        Position { txid: 900, seq: 0 },
        Position {
            txid: 900,
            seq: (1_i64 << 40) + 1,
        },
    ] {
        let mut h = highwater();
        let mut s = suffix();
        s.cut = Some(invalid);
        assert_eq!(
            decide(&h, &certificate(), &s, &[]),
            Err(Closed::SuffixShape)
        );
        h.covered_cut = Some(invalid);
        s.after = h.covered_cut;
        s.cut = None;
        s.count = 0;
        s.min_accepted_at = None;
        assert_eq!(
            decide(&h, &certificate(), &s, &[]),
            Err(Closed::SuffixShape)
        );
    }
}

#[test]
fn the_certificate_position_must_be_covered_by_the_surviving_highwater() {
    for cut in [None, Some(position(89))] {
        let h = ParentHighwater {
            covered_cut: cut,
            ..highwater()
        };
        let s = RecoverySuffix {
            after: cut,
            ..suffix()
        };
        assert_eq!(
            decide(&h, &certificate(), &s, &[]),
            Err(Closed::CertificateAheadOfHighwater)
        );
    }
}

//! Exercise the private framing path separately from the kernel boundary.
//! No same-UID exception exists for publishing via the public API.
#![allow(clippy::unwrap_used)]
use super::super::{
    MIN_FREE_BYTES,
    tests::{Root, binding, expected},
};
use super::*;

fn setup(name: &str) -> (Root, SeedStore, Binding, Cursor) {
    let root = Root::new(name);
    let config = root.config(MIN_FREE_BYTES);
    let store = SeedStore::open(&config, config.producer_uid).unwrap();
    let b = binding(Uuid::new_v4(), ArtifactKind::SeedVerification);
    let c = Cursor {
        origin: b.target,
        position: Some(Position { txid: 12, seq: 22 }),
    };
    (root, store, b, c)
}

fn sections(b: &Binding, c: Cursor) -> (Vec<Part>, Vec<Part>) {
    let key = HourKey {
        organization: Uuid::from_u128(42),
        project: Uuid::from_u128(44),
        environment: "production".into(),
        source: "trusted_server".into(),
        hour: b.scope.from_hour,
    };
    let boundary = Position { txid: 8, seq: 19 };
    (
        vec![
            Part::Cp {
                binding: b.clone(),
                cut: c,
                snapshot: [1; 32],
            },
            Part::Production {
                id: Uuid::from_u128(23),
            },
            Part::Actual {
                key: key.clone(),
                open: 8,
                sealed: 4,
                late: 1,
                correction: -3,
            },
        ],
        vec![
            Part::Journal {
                binding: b.clone(),
                cut: c,
                seed_generations: 0,
            },
            Part::Segment {
                origin: b.target,
                from_hour: b.scope.from_hour,
                to_hour: b.scope.to_hour,
                from_cut: None,
                to_cut: Some(boundary),
                sha256: [2; 32],
            },
            Part::Hourly {
                key: key.clone(),
                billable: 8,
                diagnostic: 0,
            },
            Part::Segment {
                origin: b.target,
                from_hour: b.scope.from_hour,
                to_hour: b.scope.to_hour,
                from_cut: Some(boundary),
                to_cut: c.position,
                sha256: [3; 32],
            },
            Part::Hourly {
                key,
                billable: 2,
                diagnostic: 0,
            },
        ],
    )
}

async fn framed(
    store: &SeedStore,
    b: &Binding,
    c: Cursor,
    cp: Vec<Part>,
    source: Vec<Part>,
) -> Result<Receipt, Closed> {
    let (a, worker) = UnixStream::pair().unwrap();
    let (j, ingest) = UnixStream::pair().unwrap();
    let (left, right, result) = tokio::join!(
        send_section(a, cp),
        send_section(j, source),
        store.capture_pinned(b, c, || async { Ok((worker, ingest)) })
    );
    if result.is_ok() {
        left.unwrap();
        right.unwrap();
    }
    result
}

#[tokio::test]
async fn relayed_parts_must_reproduce_both_seals_and_the_full_envelope() {
    let (_root, store, b, c) = setup("relay");
    let (cp, journal) = sections(&b, c);
    let receipt = framed(&store, &b, c, cp.clone(), journal.clone())
        .await
        .unwrap();
    let all: Vec<_> = cp.into_iter().chain(journal).collect();
    let replay = |parts: &[Part]| -> Result<(), Closed> {
        let mut reader = PairReplay::new(&receipt.envelope)?;
        for part in parts {
            reader.push(part)?
        }
        reader.finish()
    };
    replay(&all).unwrap();
    for index in 0..all.len() {
        let mut missing = all.clone();
        missing.remove(index);
        assert!(replay(&missing).is_err());
        let mut repeated = all.clone();
        repeated.insert(index, all[index].clone());
        assert!(replay(&repeated).is_err());
    }
    let mut changed = all.clone();
    if let Part::Actual { open, .. } = &mut changed[2] {
        *open += 1;
    }
    assert_eq!(replay(&changed), Err(Closed::Conflict));
    let mut moved = all;
    moved.swap(1, 2);
    assert!(replay(&moved).is_err());
}

#[tokio::test]
async fn paired_full_replay_reuses_the_cut_and_detects_same_size_corruption() {
    let (root, store, b, c) = setup("verification-replay");
    let (mut cp, source) = sections(&b, c);
    cp.splice(
        2..2,
        (24..620).map(|id| Part::Production {
            id: Uuid::from_u128(id),
        }),
    );
    assert!(store.verification_body(&b, c).unwrap().is_none());
    let receipt = framed(&store, &b, c, cp.clone(), source.clone())
        .await
        .unwrap();
    let cfg = root.config(MIN_FREE_BYTES);
    let reopened = SeedStore::open(&cfg, cfg.producer_uid).unwrap();
    let mut body = reopened.verification_body(&b, c).unwrap().unwrap();
    assert_eq!(body.receipt(), &receipt);
    let mut all = Vec::new();
    while let Some(page) = body.next_page().unwrap() {
        assert!(page.len() <= 512);
        all.extend(page);
    }
    cp.extend(source);
    assert_eq!(all, cp);
    let newer = Cursor {
        position: Some(Position { txid: 13, seq: 23 }),
        ..c
    };
    assert_eq!(
        reopened.verification_body(&b, newer).unwrap_err(),
        Closed::Conflict
    );
    let mut wider = b.clone();
    wider.scope.to_hour += chrono::Duration::hours(1);
    assert_eq!(
        reopened.verification_body(&wider, c).unwrap_err(),
        Closed::Conflict
    );
    let mut launches = 0;
    let retry = reopened
        .capture_or_replay(&b, c, || {
            launches += 1;
            async { Err(Closed::Session) }
        })
        .await;
    assert_eq!(retry, Ok(receipt));
    assert_eq!(launches, 0);
    let path = cfg
        .root
        .join(b.target.dataset_id.to_string())
        .join(b.operation_id.to_string())
        .join("seed_verification.body");
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[1] ^= 1;
    std::fs::write(path, bytes).unwrap();
    let corrupt = reopened
        .capture_or_replay(&b, c, || {
            launches += 1;
            async { Err(Closed::Session) }
        })
        .await;
    assert_eq!(corrupt, Err(Closed::Partial));
    assert_eq!(launches, 0);
    assert_eq!(
        reopened.verification_body(&b, c).unwrap_err(),
        Closed::Partial
    );
}

#[tokio::test]
async fn two_connections_from_one_peer_cannot_publish() {
    let (_root, store, b, c) = setup("verification-pins");
    let pin = expected(b.operation_id);
    for second in [
        pin,
        Expected {
            producer_pid: pin.producer_pid + 1,
            producer_uid: pin.producer_uid + 1,
            ..pin
        },
    ] {
        let (_, a) = UnixStream::pair().unwrap();
        let (_, j) = UnixStream::pair().unwrap();
        assert_eq!(
            store
                .capture_verification(&b, c, (pin, a), (second, j))
                .await,
            Err(Closed::Session)
        );
    }
    assert!(store.verification_body(&b, c).unwrap().is_none());
}

#[tokio::test]
async fn malformed_sections_never_issue_a_receipt_or_reuse_a_partial_slot() {
    let (_root, store, mut b, c) = setup("verification-closed");
    for i in 0..8 {
        b.operation_id = Uuid::new_v4();
        let (mut cp, mut journal) = sections(&b, c);
        match i {
            0 => journal = cp.clone(),
            1 => cp.push(journal[0].clone()),
            2 => cp.push(cp[2].clone()),
            3 => journal.truncate(3),
            4 => {
                if let Part::Segment { from_cut, .. } = &mut journal[3] {
                    *from_cut = None
                }
            }
            5 => {
                if let Part::Journal { binding, .. } = &mut journal[0] {
                    binding.operation_id = Uuid::new_v4()
                }
            }
            6 => {
                if let Part::Cp { cut, .. } = &mut cp[0] {
                    cut.position = Some(Position { txid: 11, seq: 21 })
                }
            }
            _ => {
                if let Part::Journal {
                    seed_generations, ..
                } = &mut journal[0]
                {
                    *seed_generations = 1
                }
            }
        }
        assert_eq!(
            framed(&store, &b, c, cp, journal).await,
            Err(Closed::Envelope)
        );
        assert_eq!(store.verification_body(&b, c).unwrap_err(), Closed::Partial);
        let (cp, journal) = sections(&b, c);
        assert_eq!(
            framed(&store, &b, c, cp, journal).await,
            Err(Closed::Partial)
        );
    }
}

#[tokio::test]
async fn truncated_or_invalid_seal_cannot_be_a_zero_hour_result() {
    let (_root, store, mut b, c) = setup("verification-seal");
    for corrupt in [false, true] {
        b.operation_id = Uuid::new_v4();
        let (cp, journal) = sections(&b, c);
        let (a, worker) = UnixStream::pair().unwrap();
        let (mut j, ingest) = UnixStream::pair().unwrap();
        let send = async move {
            for part in journal {
                write_frame(
                    &mut j,
                    &Record::VerificationPart {
                        part: Box::new(part),
                    },
                )
                .await
                .unwrap();
            }
            if corrupt {
                write_frame(
                    &mut j,
                    &Record::VerificationSeal {
                        rows: 5,
                        digest: [42; 32],
                    },
                )
                .await
                .unwrap();
            }
            j.shutdown().await.unwrap();
        };
        let (_, _, result) = tokio::join!(
            send_section(a, cp),
            send,
            store.capture_pinned(&b, c, || async { Ok((worker, ingest)) })
        );
        assert_eq!(
            result,
            Err(if corrupt {
                Closed::Envelope
            } else {
                Closed::Partial
            })
        );
        assert_eq!(store.verification_body(&b, c).unwrap_err(), Closed::Partial);
    }
}

#[tokio::test]
async fn bounded_frames_reject_oversize_and_foreign_receipt_before_decode() {
    use std::os::unix::fs::symlink;
    let (root, store, b, c) = setup("verification-bounds");
    let (mut a, worker) = UnixStream::pair().unwrap();
    let (_, ingest) = UnixStream::pair().unwrap();
    let oversized = vec![b' '; FRAME + 1];
    let (_, result) = tokio::join!(
        a.write_all(&oversized),
        store.capture_pinned(&b, c, || async { Ok((worker, ingest)) })
    );
    assert_eq!(result, Err(Closed::Cap));
    let dir = root
        .config(MIN_FREE_BYTES)
        .root
        .join(b.target.dataset_id.to_string())
        .join(b.operation_id.to_string());
    symlink(
        dir.join("seed_verification.reserve"),
        dir.join("seed_verification.receipt"),
    )
    .unwrap();
    assert_eq!(store.verification_body(&b, c).unwrap_err(), Closed::Partial);
}

#[tokio::test]
async fn ordinary_actor_refuses_to_reserve_a_verification_even_for_its_own_peer() {
    use super::super::tests::session;
    use crate::budget_sampler::seed::{SeedSink, fixtures::RecordsStream};
    let (root, store, b, c) = setup("verification-single");
    let (sink, task) = session(
        &root.config(MIN_FREE_BYTES),
        expected(b.operation_id),
        b.operation_id,
    )
    .await;
    let mut sink = sink.unwrap();
    let mut body = RecordsStream {
        records: Default::default(),
        cut: c,
    };
    assert_eq!(sink.put(&b, &mut body).await, Err(Closed::Provenance));
    sink.finish().await.unwrap();
    assert_eq!(task.await.unwrap(), Ok(()));
    assert!(store.verification_body(&b, c).unwrap().is_none());
}

#[test]
fn paired_scope_rejects_zero_foreign_origin_and_other_artifacts() {
    let (_root, store, b, c) = setup("verification-cut");
    for cut in [
        Cursor {
            position: Some(Position { txid: 1, seq: 0 }),
            ..c
        },
        Cursor {
            position: Some(Position { txid: 0, seq: 1 }),
            ..c
        },
        Cursor {
            origin: Origin {
                activation_id: Uuid::new_v4(),
                ..c.origin
            },
            ..c
        },
    ] {
        assert_eq!(
            store.verification_body(&b, cut).unwrap_err(),
            Closed::Provenance
        );
    }
    let different = binding(b.operation_id, ArtifactKind::SeedGapActuals);
    assert_eq!(
        store.verification_body(&different, c).unwrap_err(),
        Closed::Provenance
    );
}

#[tokio::test]
async fn legacy_single_stream_body_cannot_be_reused_as_a_paired_receipt() {
    let (_root, store, b, c) = setup("verification-legacy");
    // Simulate a pre-upgrade reservation. Its envelope and bytes agree,
    // but no authenticated CP or journal section was ever collected.
    let Slot::New(mut file) = store.begin(&b).unwrap() else {
        panic!("fresh slot")
    };
    file.add(&Record::Cut { cursor: c }).unwrap();
    file.publish(c).unwrap();
    assert_eq!(
        store.verification_body(&b, c).unwrap_err(),
        Closed::Envelope
    );
}

#[tokio::test]
async fn promotion_is_exactly_one_parent_and_a_segment_boundary() {
    let (_root, store, mut b, c) = setup("verification-promotion");
    for change in 0..7 {
        b.operation_id = Uuid::new_v4();
        let (cp, mut journal) = sections(&b, c);
        let mut parent = Origin {
            activation_id: Uuid::new_v4(),
            epoch: b.target.epoch - 1,
            ..b.target
        };
        let mut boundary = Position { txid: 8, seq: 19 };
        if let Part::Segment { origin, .. } = &mut journal[1] {
            *origin = parent;
        }
        match change {
            0 => parent.dataset_id = Uuid::new_v4(),
            1 => parent.activation_id = b.target.activation_id,
            2 => parent.epoch += 1,
            3 => boundary.seq += 1,
            4 => boundary.seq -= 1,
            5 => {
                if let Part::Segment { origin, .. } = &mut journal[3] {
                    *origin = parent;
                }
            }
            _ => (),
        }
        journal[0] = Part::PromotedJournal {
            binding: b.clone(),
            cut: c,
            parent,
            boundary: Some(boundary),
        };
        let result = framed(&store, &b, c, cp, journal).await;
        if change == 6 {
            let receipt = result.unwrap();
            assert_eq!(
                store.verification_body(&b, c).unwrap().unwrap().receipt(),
                &receipt
            );
        } else {
            assert!(result.is_err(), "change {change}");
        }
    }
}

#[tokio::test]
async fn nonbottom_body_and_retained_tail_preserve_their_own_hour_ranges() {
    let (_root, store, mut b, c) = setup("verification-hour-ranges");
    let split = b.scope.from_hour + chrono::Duration::hours(1);
    for change in 0..5 {
        b.operation_id = Uuid::new_v4();
        let (cp, mut source) = sections(&b, c);
        if let Part::Segment {
            from_cut, to_hour, ..
        } = &mut source[1]
        {
            *from_cut = Some(Position { txid: 5, seq: 7 });
            *to_hour = split;
            if change == 1 {
                *from_cut = Some(Position { txid: 9, seq: 12 });
            }
        }
        if let Part::Segment {
            from_hour, to_hour, ..
        } = &mut source[3]
        {
            *from_hour = split;
            if change == 2 {
                *from_hour = b.scope.to_hour;
                *to_hour = b.scope.to_hour + chrono::Duration::hours(1);
            }
            if change == 3 {
                *from_hour = b.scope.from_hour;
                *to_hour = split;
            }
        }
        if let Part::Hourly { key, .. } = &mut source[4]
            && change != 0
            && change != 3
        {
            key.hour = split;
        }
        let result = framed(&store, &b, c, cp, source).await;
        assert_eq!(result.is_ok(), change == 4, "change {change}");
    }
}

#[tokio::test]
async fn only_the_first_reservation_can_start_the_services() {
    let (_root, store, b, c) = setup("verification-race");
    let mut launches = 0;
    let start = || {
        launches += 1;
        async {
            let rival = store
                .capture_or_replay(&b, c, || async { Err(Closed::Scope) })
                .await;
            assert_eq!(rival, Err(Closed::Partial));
            Err(Closed::Session)
        }
    };
    assert_eq!(
        store.capture_or_replay(&b, c, start).await,
        Err(Closed::Session)
    );
    let later = store
        .capture_or_replay(&b, c, || {
            launches += 1;
            async { Err(Closed::Scope) }
        })
        .await;
    assert_eq!(later, Err(Closed::Partial));
    assert_eq!(launches, 1);
}

fn with_empty_body(b: &Binding, c: Cursor, promoted: bool) -> (Vec<Part>, Vec<Part>) {
    let (mut cp, mut journal) = sections(b, c);
    let mut origin = b.target;
    if promoted {
        origin.activation_id = Uuid::new_v4();
        origin.epoch -= 1;
        journal[0] = Part::PromotedJournal {
            binding: b.clone(),
            cut: c,
            parent: origin,
            boundary: None,
        };
    }
    journal[1] = Part::Segment {
        origin,
        from_hour: b.scope.from_hour,
        to_hour: b.scope.to_hour,
        from_cut: None,
        to_cut: None,
        sha256: [2; 32],
    };
    journal.remove(2);
    if c.position.is_none() {
        cp.truncate(2);
        journal.truncate(2);
    } else if let Part::Segment { from_cut, .. } = &mut journal[2] {
        *from_cut = None;
    }
    (cp, journal)
}

#[test]
fn explicit_nulls_are_required_for_bottom_on_the_wire() {
    let (_root, _store, b, mut c) = setup("verification-bottom-wire");
    c.position = None;
    let (cp, promoted) = with_empty_body(&b, c, true);
    let (_, live) = with_empty_body(&b, c, false);
    for part in [&cp[0], &promoted[0], &live[0], &live[1]] {
        let wire = serde_json::to_value(part).unwrap();
        assert_eq!(&serde_json::from_value::<Part>(wire.clone()).unwrap(), part);
        if wire.get("cut").is_some() {
            let mut missing = wire.clone();
            missing["cut"].as_object_mut().unwrap().remove("position");
            assert!(serde_json::from_value::<Part>(missing).is_err());
        }
        for field in ["from_cut", "to_cut", "boundary"] {
            if wire.get(field).is_some() {
                let mut missing = wire.clone();
                missing.as_object_mut().unwrap().remove(field);
                assert!(serde_json::from_value::<Part>(missing).is_err());
            }
        }
    }
}

#[tokio::test]
async fn bottom_replays_with_or_without_a_promotion_and_subsequent_increments() {
    let (_root, store, mut b, cut) = setup("verification-bottom-ok");
    for position in [None, cut.position] {
        let c = Cursor { position, ..cut };
        for promoted in [false, true] {
            b.operation_id = Uuid::new_v4();
            let (mut cp, journal) = with_empty_body(&b, c, promoted);
            let receipt = framed(&store, &b, c, cp.clone(), journal.clone())
                .await
                .unwrap();
            let mut replay = store.verification_body(&b, c).unwrap().unwrap();
            assert_eq!(replay.receipt(), &receipt);
            cp.extend(journal);
            assert_eq!(replay.next_page().unwrap(), Some(cp));
            assert_eq!(replay.next_page().unwrap(), None);
        }
    }
}

#[tokio::test]
async fn bottom_needs_a_single_empty_initial_segment_and_matching_increment() {
    let (_root, store, mut b, cut) = setup("verification-bottom-reject");
    for change in 0..10 {
        b.operation_id = Uuid::new_v4();
        let c = Cursor {
            position: if change < 5 { None } else { cut.position },
            ..cut
        };
        let (mut cp, mut journal) = with_empty_body(&b, c, true);
        let (full_cp, full_journal) = sections(&b, cut);
        match change {
            0 => journal.truncate(1),
            1 => cp.push(full_cp[2].clone()),
            2 => journal.push(full_journal[2].clone()),
            3 => journal.push(journal[1].clone()),
            4 => {
                if let Part::Segment { from_cut, .. } = &mut journal[1] {
                    *from_cut = cut.position;
                }
            }
            5 => {
                journal.remove(1);
            }
            6 => {
                if let Part::Segment { from_cut, .. } = &mut journal[2] {
                    *from_cut = Some(Position { txid: 1, seq: 1 });
                }
            }
            7 => journal.insert(2, full_journal[2].clone()),
            8 => {
                if let Part::Segment { origin, .. } = &mut journal[1] {
                    *origin = b.target;
                }
            }
            _ => {
                if let Part::PromotedJournal { parent, .. } = journal[0].clone()
                    && let Part::Segment { origin, .. } = &mut journal[2]
                {
                    *origin = parent;
                }
            }
        }
        assert_eq!(
            framed(&store, &b, c, cp, journal).await,
            Err(Closed::Envelope),
            "change {change}"
        );
        assert_eq!(store.verification_body(&b, c).unwrap_err(), Closed::Partial);
    }
}

#[tokio::test]
async fn independent_streams_must_match_each_original_row_without_republishing() {
    let (_root, store, b, c) = setup("fresh-pair");
    let (cp, journal) = sections(&b, c);
    let receipt = framed(&store, &b, c, cp.clone(), journal.clone())
        .await
        .unwrap();
    for case in 0..4 {
        let (mut current, mut hours) = (cp.clone(), journal.clone());
        if let Part::Actual { open, sealed, .. } = &mut current[2]
            && case == 1
        {
            *open -= 1;
            *sealed += 1;
        }
        if let Part::Hourly {
            billable,
            diagnostic,
            ..
        } = &mut hours[2]
            && case == 2
        {
            *billable -= 1;
            *diagnostic += 1;
        }
        if case == 3 {
            current[1] = Part::Production {
                id: Uuid::from_u128(24),
            };
        }
        let (a, worker) = UnixStream::pair().unwrap();
        let (j, ingest) = UnixStream::pair().unwrap();
        let (left, right, result) = tokio::join!(
            send_section(a, current),
            send_section(j, hours),
            compare_streams(&receipt, worker, ingest)
        );
        left.unwrap();
        right.unwrap();
        assert_eq!(
            result,
            if case == 0 {
                Ok(())
            } else {
                Err(Closed::Conflict)
            }
        );
    }
    let (a, worker) = UnixStream::pair().unwrap();
    let (j, ingest) = UnixStream::pair().unwrap();
    drop(a);
    drop(j);
    assert_eq!(
        compare_streams(&receipt, worker, ingest).await,
        Err(Closed::Partial)
    );
    assert_eq!(
        store.verification_body(&b, c).unwrap().unwrap().receipt(),
        &receipt
    );
}

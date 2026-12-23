#![allow(clippy::unwrap_used)]
use super::super::tests::{Root, binding, expected, session};
use super::*;
use crate::budget_sampler::seed::{
    Operation, Position, ReadRequest, SeedSink, SourceContext, fixtures::RecordsStream,
};
use std::fs;

fn setup(name: &str) -> (Root, SeedStore) {
    let root = Root::new(name);
    let cfg = root.config(0);
    let store = SeedStore::open(&cfg, cfg.producer_uid).unwrap();
    (root, store)
}

fn inputs(store: &SeedStore, one: bool, recaptured: bool, mismatch: bool) -> Header {
    journal_inputs(store, one, recaptured, mismatch, &[], &[])
}
fn journal_inputs(
    store: &SeedStore,
    one: bool,
    recaptured: bool,
    mismatch: bool,
    quota: &[Record],
    retained: &[Record],
) -> Header {
    let mut b = binding(Uuid::new_v4(), ArtifactKind::SeedGapActuals);
    if one {
        b.scope.organization = OrganizationScope::One(Uuid::from_u128(123));
    }
    let mut origin = b.target;
    origin.epoch = 1;
    origin.activation_id = Uuid::from_u128(99);
    let cut = Cursor {
        origin,
        position: Some(Position { txid: 20, seq: 22 }),
    };
    let cursor = Cursor {
        origin,
        position: Some(Position { txid: 30, seq: 33 }),
    };
    let certificate_id = Uuid::from_u128(77);
    let operation = Operation {
        operation_id: b.operation_id,
        target: b.target,
        scope: b.scope.clone(),
        source: SourceContext {
            ordinary_certificate_id: certificate_id,
            cp_cursor: cut,
            frozen_cut: cursor,
            hourly_body: None,
            prior_input_body: None,
        },
    };
    let publish = |kind, record, cursor| {
        let Slot::New(mut file) = store.begin(&operation.binding(kind)).unwrap() else {
            panic!("fresh input")
        };
        file.add(&record).unwrap();
        let body = if kind == ArtifactKind::SeedSource {
            quota
        } else {
            retained
        };
        for r in body {
            file.add(r).unwrap();
        }
        file.publish(cursor).unwrap()
    };
    let source = publish(
        ArtifactKind::SeedSource,
        Record::Source {
            operation: operation.clone(),
            cursor,
            snapshot: "held".into(),
            true_hourly: true,
            ordinary: Some(Box::new(test_seal(&operation))),
        },
        cursor,
    );
    let record = if recaptured {
        Record::OverlapRecaptured {
            operation: operation.clone(),
            source: source.clone(),
            source_snapshot: "held".into(),
            snapshot: "later".into(),
            source_sha256: source.envelope.sha256,
        }
    } else {
        Record::Overlap {
            operation: operation.clone(),
            source: source.clone(),
            snapshot: "held".into(),
        }
    };
    let overlap = publish(
        ArtifactKind::SeedOverlap,
        record,
        if mismatch { cut } else { cursor },
    );
    Header {
        binding: b,
        cut,
        certificate_id,
        certificate_sha256: [5; 32],
        archive: None,
        source: ReceiptRef::from(&source),
        overlap: ReceiptRef::from(&overlap),
        exposure: ReceiptRef {
            id: Uuid::from_u128(29),
            sha256: [6; 32],
        },
    }
}

fn row(h: &Header, n: u128) -> Row {
    Row {
        key: HourKey {
            organization: Uuid::from_u128(123),
            project: Uuid::from_u128(n),
            environment: "production".into(),
            source: "trusted_server".into(),
            hour: h.binding.scope.from_hour,
        },
        open: 1,
        sealed: i64::MAX,
        late: 2,
        correction: i64::MIN,
    }
}

// Exercise framing with a private socket pair. The public method separately
// refuses peers running under the actor's own UID.
async fn framed(store: &SeedStore, h: &Header, rows: Vec<Row>) -> Receipt {
    let Slot::New(mut file) = store.begin(&h.binding).unwrap() else {
        panic!("fresh slot")
    };
    let (a, b) = UnixStream::pair().unwrap();
    let (sent, received) =
        tokio::join!(send(a, h.clone(), [9; 32], rows), receive(b, h, &mut file));
    sent.unwrap();
    received.unwrap();
    file.publish(h.cut).unwrap()
}

#[tokio::test]
async fn gap_retry_replays_the_same_signed_paged_snapshot_and_held_inputs() {
    let (root, store) = setup("gap-replay");
    for one in [false, true] {
        let mut h = inputs(&store, one, one, false);
        if one {
            h.archive = Some(ReceiptRef {
                id: Uuid::from_u128(40),
                sha256: [11; 32],
            });
        }
        let mut rows: Vec<_> = (1..=600).map(|n| row(&h, n)).collect();
        rows[0].sealed = 0;
        rows[0].late = 0;
        rows[0].correction = -2;
        let receipt = framed(&store, &h, rows.clone()).await;
        let cfg = root.config(0);
        let reopened = SeedStore::open(&cfg, cfg.producer_uid).unwrap();
        assert_eq!(
            reopened
                .capture_gap_or_replay(&h, || async { panic!("relaunched") })
                .await,
            Ok(receipt.clone())
        );
        let mut body = reopened.gap_body(&h).unwrap().unwrap();
        assert_eq!(body.receipt(), &receipt);
        assert_eq!(body.snapshot(), [9; 32]);
        let mut out = Vec::new();
        while let Some(page) = body.next_page().unwrap() {
            assert!(page.len() <= 512);
            out.extend(page);
        }
        assert_eq!(out, rows);
        for change in 0..10 {
            let mut other = h.clone();
            match change {
                0 => other.certificate_sha256[2] ^= 1,
                1 => other.archive = Some(other.exposure),
                2 => other.source.id = Uuid::new_v4(),
                3 => other.overlap.sha256[0] ^= 1,
                4 => other.exposure.sha256[3] ^= 1,
                5 => other.binding.scope.to_hour += chrono::Duration::hours(1),
                6 => other.cut.position = None,
                7 => other.certificate_id = Uuid::new_v4(),
                8 => {
                    other.binding.scope.organization = OrganizationScope::One(Uuid::from_u128(199))
                }
                _ => other.binding.target.activation_id = Uuid::new_v4(),
            }
            assert!(
                reopened
                    .capture_gap_or_replay(&other, || async { panic!("relaunched") })
                    .await
                    .is_err(),
                "change {change}"
            );
        }
        let dir = cfg
            .root
            .join(h.binding.target.dataset_id.to_string())
            .join(h.binding.operation_id.to_string());
        for kind in ["seed_source", "seed_overlap", "seed_gap_actuals"] {
            let path = dir.join(format!("{kind}.body"));
            let bytes = fs::read(&path).unwrap();
            let mut bad = bytes.clone();
            bad[0] ^= 1;
            fs::write(&path, bad).unwrap();
            assert!(
                reopened
                    .capture_gap_or_replay(&h, || async { panic!("recaptured") })
                    .await
                    .is_err()
            );
            fs::write(path, bytes).unwrap();
        }
    }
}

#[tokio::test]
async fn gap_only_sealed_empty_body_counts_as_empty() {
    let (_root, store) = setup("gap-empty");
    let h = inputs(&store, true, false, false);
    let receipt = framed(&store, &h, vec![]).await;
    assert_eq!(receipt.envelope.row_count, 2);
    let mut empty = store.gap_body(&h).unwrap().unwrap();
    assert_eq!(empty.next_page().unwrap(), Some(vec![]));
    assert_eq!(empty.next_page().unwrap(), None);
    for change in 0..5 {
        let h = inputs(&store, true, false, false);
        let Slot::New(mut file) = store.begin(&h.binding).unwrap() else {
            panic!("fresh")
        };
        let (mut a, b) = UnixStream::pair().unwrap();
        let mut head = h.clone();
        if change == 1 {
            head.certificate_sha256[2] ^= 1;
        }
        let header = Record::GapHeader {
            header: Box::new(head),
            snapshot: [1; 32],
        };
        let mut d = DigestState::default();
        d.add(&header).unwrap();
        let env = d.envelope(h.binding.clone(), h.cut);
        let seal = Record::GapSeal {
            rows: 1,
            digest: if change == 2 { [1; 32] } else { env.sha256 },
        };
        let emit = async move {
            if change == 4 {
                let _ = a.write_all(&vec![b'x'; FRAME + 1]).await;
            } else {
                write_frame(&mut a, &header).await.unwrap();
                if change >= 2 {
                    write_frame(&mut a, &seal).await.unwrap();
                }
                if change == 3 {
                    write_frame(&mut a, &seal).await.unwrap();
                }
            }
            let _ = a.shutdown().await;
        };
        let (_, got) = tokio::join!(emit, receive(b, &h, &mut file));
        assert!(got.is_err(), "change {change}");
        file.abandon();
        assert_eq!(store.gap_body(&h).unwrap_err(), Closed::Partial);
    }
}

#[test]
fn gap_closed_wire_signed_counts_and_strict_order() {
    let (_root, store) = setup("gap-shape");
    let h = inputs(&store, true, false, false);
    let wire = serde_json::to_value(&h).unwrap();
    assert!(wire["archive"].is_null());
    let mut bad = wire.clone();
    bad.as_object_mut().unwrap().remove("archive");
    assert!(serde_json::from_value::<Header>(bad).is_err());
    let mut bad = wire;
    bad["cut"].as_object_mut().unwrap().remove("position");
    assert!(serde_json::from_value::<Header>(bad).is_err());
    let mut check = Check::default();
    check
        .push(
            &h,
            &Record::GapHeader {
                header: Box::new(h.clone()),
                snapshot: [8; 32],
            },
        )
        .unwrap();
    check
        .push(&h, &Record::GapActual { row: row(&h, 2) })
        .unwrap();
    for change in 0..12 {
        let mut r = row(&h, 3);
        match change {
            0 => r.key.project = Uuid::from_u128(1),
            1 => r.key.project = Uuid::from_u128(2),
            2 => r.key.organization = Uuid::from_u128(129),
            3 => r.key.hour = h.binding.scope.to_hour,
            4 => r.open = -1,
            5 => r.sealed = -1,
            6 => r.late = -1,
            7 => r.correction = 1,
            8 => r.key.environment = "other".into(),
            9 => r.key.source = "other".into(),
            10 => r.key.hour += chrono::Duration::minutes(1),
            _ => r.key.project = Uuid::nil(),
        }
        assert!(
            check.push(&h, &Record::GapActual { row: r }).is_err(),
            "change {change}"
        );
    }
}

#[tokio::test]
async fn gap_never_launches_on_wrong_input_or_partial_slot() {
    let (root, store) = setup("gap-launch");
    let wrong = inputs(&store, false, false, true);
    assert_eq!(
        store
            .capture_gap_or_replay(&wrong, || async { panic!("ignored cursor mismatch") })
            .await,
        Err(Closed::Conflict)
    );
    let h = inputs(&store, false, false, false);
    let op = h.binding.operation_id;
    let (sink, task) = session(&root.config(0), expected(op), op).await;
    let mut sink = sink.unwrap();
    let mut records = RecordsStream {
        records: Default::default(),
        cut: h.cut,
    };
    assert_eq!(
        sink.put(&h.binding, &mut records).await,
        Err(Closed::Provenance)
    );
    assert_eq!(
        sink.readback(&ReadRequest::Slot(h.binding.clone()), 0)
            .await,
        Err(Closed::Provenance)
    );
    let fake = Receipt {
        receipt_id: Uuid::new_v4(),
        envelope: DigestState::default().envelope(h.binding.clone(), h.cut),
    };
    assert_eq!(
        sink.readback(&ReadRequest::Receipt(fake), 0).await,
        Err(Closed::Provenance)
    );
    sink.finish().await.unwrap();
    task.await.unwrap().unwrap();
    assert!(store.gap_body(&h).unwrap().is_none());
    let (_writer, actor) = UnixStream::pair().unwrap();
    let first = store
        .capture_gap_or_replay(&h, || async {
            assert_eq!(store.gap_body(&h).unwrap_err(), Closed::Partial);
            Ok((expected(op), actor))
        })
        .await;
    assert_eq!(first, Err(Closed::Session));
    assert_eq!(
        store
            .capture_gap_or_replay(&h, || async { panic!("relaunched") })
            .await,
        Err(Closed::Partial)
    );
}

#[test]
fn journal_counts_require_both_full_ordered_bodies_and_exact_overlap() {
    use crate::budget_sampler::seed::{QuotaKey, QuotaRow, RetainedRow};
    let (_root, store) = setup("gap-journal");
    let quota = QuotaRow {
        key: QuotaKey {
            organization_id: Uuid::from_u128(123),
            project_id: Uuid::from_u128(2),
            env_kind: 1,
            source_class: 2,
            bill_class: 1,
            hour: binding(Uuid::new_v4(), ArtifactKind::SeedGapActuals)
                .scope
                .from_hour,
        },
        count: 1,
    };
    let row = Record::Quota { row: quota.clone() };
    let retained = |txid| Record::Retained {
        row: RetainedRow {
            position: Position { txid, seq: 22 },
            quota: quota.clone(),
        },
    };
    for recaptured in [true, false] {
        let h = journal_inputs(
            &store,
            true,
            recaptured,
            false,
            std::slice::from_ref(&row),
            &[retained(21)],
        );
        let result = store.gap_journal(&h).unwrap();
        assert_eq!(result.counts, result.retained);
        assert_eq!(result.retained.get(&quota.key), Some(&1));
    }
    for (q, r) in [
        (vec![row.clone(), row.clone()], vec![]),
        (vec![], vec![retained(21)]),
        (vec![row.clone()], vec![retained(21), retained(22)]),
        (vec![row.clone()], vec![retained(20)]),
        (vec![row], vec![retained(31)]),
    ] {
        let h = journal_inputs(&store, true, false, false, &q, &r);
        assert!(store.gap_journal(&h).is_err());
    }
}

#[test]
fn scoped_gap_preserves_foreign_positions_without_charging_the_tenant() {
    let (_root, store) = setup("gap-foreign-position");
    let position = Position { txid: 21, seq: 22 };
    let foreign = Record::OutsideOrganization { position };
    let h = journal_inputs(
        &store,
        true,
        false,
        false,
        &[],
        std::slice::from_ref(&foreign),
    );
    let input = store.gap_journal(&h).unwrap();
    let mut expected = PositionDigest::default();
    expected.push(position);
    assert_eq!(input.positions, expected.finish());
    assert!(input.counts.is_empty());
    assert!(input.retained.is_empty());
}

#[test]
fn unscoped_or_repeated_foreign_positions_do_not_prove_coverage() {
    let (_root, store) = setup("gap-foreign-rejected");
    let foreign = Record::OutsideOrganization {
        position: Position { txid: 21, seq: 22 },
    };
    let h = journal_inputs(
        &store,
        false,
        false,
        false,
        &[],
        std::slice::from_ref(&foreign),
    );
    assert!(matches!(store.gap_journal(&h), Err(Closed::Envelope)));
    let h = journal_inputs(&store, true, false, false, &[], &[foreign.clone(), foreign]);
    assert!(matches!(store.gap_journal(&h), Err(Closed::Coverage)));
}

fn test_seal(op: &Operation) -> metrilark_metering::restore_capture::RecoverySeal {
    let c = op.source.cp_cursor;
    let p = c.position.unwrap();
    let h = op.scope.from_hour;
    metrilark_metering::restore_capture::RecoverySeal {
        certificate_id: op.source.ordinary_certificate_id,
        certificate_sha256: [5; 32],
        dataset_id: c.origin.dataset_id,
        activation_id: c.origin.activation_id,
        epoch: c.origin.epoch,
        cursor: (p.txid, p.seq),
        certificate_cursor: (p.txid, p.seq),
        ordinary_until: h,
        processed_until: h,
        sealed_until: h,
        floor_p: h,
        continuity_id: Uuid::from_u128(71),
        snapshot_sha256: [6; 32],
    }
}

#[tokio::test]
async fn ordinary_producer_cannot_inject_a_control_plane_snapshot() {
    let (root, store) = setup("single-source-rejected");
    let h = inputs(&store, false, false, false);
    let read = store.gap_journal(&h).unwrap();
    let mut op = read.operation;
    op.operation_id = Uuid::new_v4();
    let (client, task) = session(&root.config(0), expected(op.operation_id), op.operation_id).await;
    let mut sender = client.unwrap();
    let b = op.binding(ArtifactKind::SeedSource);
    let mut stream = RecordsStream {
        records: vec![Record::Source {
            operation: op.clone(),
            cursor: read.cursor,
            snapshot: read.snapshot,
            true_hourly: true,
            ordinary: Some(Box::new(read.seal)),
        }]
        .into(),
        cut: read.cursor,
    };
    assert!(sender.put(&b, &mut stream).await.is_err());
    drop(sender);
    assert_eq!(task.await.unwrap(), Err(Closed::Provenance));
    assert_eq!(
        store
            .capture_certified(&op, || async { panic!("partial retried") })
            .await,
        Err(Closed::Partial)
    );
}

#[tokio::test]
async fn certified_replay_binds_snapshot_and_does_not_relaunch_either_peer() {
    let (_root, store) = setup("certified-retry");
    let h = inputs(&store, true, false, false);
    let input = store.gap_journal(&h).unwrap();
    assert_eq!(
        store.source_plan(&input.operation),
        Ok(super::super::launch::Plan::ConfirmOnly)
    );
    let mut changed = input.operation.clone();
    changed.target.activation_id = Uuid::new_v4();
    assert_eq!(store.source_plan(&changed), Err(Closed::Conflict));
    let (held, seal) = store
        .capture_certified(&input.operation, || async { panic!("second capture") })
        .await
        .unwrap();
    assert_eq!(seal, input.seal);
    assert_eq!(ReceiptRef::from(&held.source), h.source);
    assert_eq!(ReceiptRef::from(&held.overlap), h.overlap);
    let mut other = input.operation;
    other.source.ordinary_certificate_id = Uuid::new_v4();
    assert!(
        store
            .capture_certified(&other, || async { panic!("wrong challenge") })
            .await
            .is_err()
    );
}

#[tokio::test]
async fn journal_cannot_replace_the_header_or_send_it_after_quota_rows() {
    use super::super::certified::{Reserved, check_record};
    let (_root, store) = setup("header-replacement");
    let h = inputs(&store, false, false, false);
    let input = store.gap_journal(&h).unwrap();
    let op = input.operation;
    let b = op.binding(ArtifactKind::SeedSource);
    let grant = Reserved {
        op: op.clone(),
        slot: None,
        overlap: None,
        seal: input.seal.clone(),
    };
    let mut record = Record::Source {
        operation: op,
        cursor: input.cursor,
        snapshot: input.snapshot,
        true_hourly: true,
        ordinary: Some(Box::new(input.seal)),
    };
    assert_eq!(check_record(Some(&grant), &b, &record, true), Ok(()));
    assert!(check_record(Some(&grant), &b, &record, false).is_err());
    assert!(check_record(Some(&grant), &h.binding, &record, true).is_err());
    let Record::Source {
        ordinary: Some(seal),
        ..
    } = &mut record
    else {
        panic!("fixture")
    };
    seal.snapshot_sha256[0] ^= 1;
    assert!(check_record(Some(&grant), &b, &record, true).is_err());
}

#[tokio::test]
async fn same_identity_cannot_supply_a_certified_pair_or_retry_its_reservation() {
    use super::super::verification::Producers;
    let (_root, store) = setup("paired-source-auth");
    let h = inputs(&store, false, false, false);
    let mut op = store.gap_journal(&h).unwrap().operation;
    op.operation_id = Uuid::new_v4();
    let peer = expected(op.operation_id);
    let (worker, journal) = UnixStream::pair().unwrap();
    let result = store
        .capture_certified(&op, || async {
            Ok(Producers {
                worker: (peer, worker),
                journal: (peer, journal),
            })
        })
        .await;
    assert_eq!(result, Err(Closed::Session));
    assert_eq!(
        store
            .capture_certified(&op, || async { panic!("relaunched") })
            .await,
        Err(Closed::Partial)
    );
}

#[tokio::test]
async fn failed_pair_reserves_both_slots_before_launch() {
    let (root, store) = setup("no-generic-overlap");
    let h = inputs(&store, false, false, false);
    let mut op = store.gap_journal(&h).unwrap().operation;
    op.operation_id = Uuid::new_v4();
    assert!(store.read_certified(&op).is_err());
    assert_eq!(
        store.source_plan(&op),
        Ok(super::super::launch::Plan::BeforeArchive)
    );
    for kind in [ArtifactKind::SeedSource, ArtifactKind::SeedOverlap] {
        assert_eq!(
            store.find(op.target.dataset_id, op.operation_id, kind),
            Ok(None)
        );
    }
    let result = store
        .capture_certified(&op, || async {
            for kind in [ArtifactKind::SeedSource, ArtifactKind::SeedOverlap] {
                assert_eq!(
                    store.find(op.target.dataset_id, op.operation_id, kind),
                    Err(Closed::Partial)
                );
            }
            Err(Closed::Session)
        })
        .await;
    assert_eq!(result, Err(Closed::Session));
    assert_eq!(store.source_plan(&op), Err(Closed::Partial));
    let (client, task) = session(&root.config(0), expected(op.operation_id), op.operation_id).await;
    let mut sender = client.unwrap();
    let mut stream = RecordsStream {
        records: Vec::new().into(),
        cut: op.source.frozen_cut,
    };
    assert_eq!(
        sender
            .put(&op.binding(ArtifactKind::SeedOverlap), &mut stream)
            .await,
        Err(Closed::Partial)
    );
    sender.finish().await.unwrap();
    task.await.unwrap().unwrap();
}

fn intent_fixture(name: &str) -> (Root, SeedStore, Operation, std::path::PathBuf) {
    let root = Root::new(name);
    let mut cfg = root.config(0);
    cfg.root = cfg.root.canonicalize().unwrap();
    let store = SeedStore::open(&cfg, cfg.producer_uid).unwrap();
    let b = binding(Uuid::new_v4(), ArtifactKind::SeedSource);
    let dir = cfg
        .root
        .join(b.target.dataset_id.to_string())
        .join(b.operation_id.to_string());
    let mut origin = b.target;
    origin.epoch = 1;
    origin.activation_id = Uuid::from_u128(99);
    let op = Operation {
        operation_id: b.operation_id,
        target: b.target,
        scope: b.scope,
        source: SourceContext {
            ordinary_certificate_id: Uuid::from_u128(77),
            cp_cursor: Cursor {
                origin,
                position: Some(Position { txid: 20, seq: 22 }),
            },
            frozen_cut: Cursor {
                origin,
                position: Some(Position { txid: 30, seq: 33 }),
            },
            hourly_body: None,
            prior_input_body: None,
        },
    };
    (root, store, op, dir)
}

#[test]
fn source_intent_reopens_before_reservation_and_rejects_rebinding() {
    use std::os::unix::fs::MetadataExt as _;
    let (root, store, op, dir) = intent_fixture("intent-reopen");
    let id = Uuid::new_v4();
    assert_eq!(store.check_source_intent(&op, id), Err(Closed::Partial));
    assert_eq!(
        store.pin_source_intent(&op, Uuid::nil()),
        Err(Closed::Provenance)
    );
    assert!(!dir.exists());
    store.pin_source_intent(&op, id).unwrap();
    let path = dir.join("source_intent.body");
    let original = fs::metadata(&path).unwrap();
    assert_eq!(original.len(), 32);
    assert_eq!(original.mode() & 0o7777, 0o600);
    assert_eq!(original.nlink(), 1);
    let mut cfg = root.config(0);
    cfg.root = cfg.root.canonicalize().unwrap();
    let reopened = SeedStore::open(&cfg, cfg.producer_uid).unwrap();
    for change in 0..5 {
        let mut other = op.clone();
        let mut pause = id;
        match change {
            0 => pause = Uuid::new_v4(),
            1 => other.source.ordinary_certificate_id = Uuid::new_v4(),
            2 => other.source.cp_cursor.position = None,
            3 => other.target.activation_id = Uuid::new_v4(),
            _ => other.scope.organization = OrganizationScope::One(Uuid::new_v4()),
        }
        assert_eq!(
            reopened.check_source_intent(&other, pause),
            Err(Closed::Conflict)
        );
        assert_eq!(
            reopened.pin_source_intent(&other, pause),
            Err(Closed::Conflict)
        );
    }
    reopened.pin_source_intent(&op, id).unwrap();
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    let Slot::New(writer) = reopened
        .begin(&op.binding(ArtifactKind::SeedSource))
        .unwrap()
    else {
        panic!("source was not reserved yet")
    };
    writer.abandon();
    reopened.pin_source_intent(&op, id).unwrap();
    reopened.check_source_intent(&op, id).unwrap();
    assert_eq!(reopened.source_plan(&op), Err(Closed::Partial));
    assert_eq!(fs::metadata(path).unwrap().ino(), original.ino());
}

#[test]
fn source_intent_never_adopts_legacy_partial_or_complete_inputs() {
    use std::os::unix::fs::{DirBuilderExt as _, symlink};
    let (_root, store, op, dir) = intent_fixture("intent-legacy");
    let id = Uuid::new_v4();
    let h = inputs(&store, false, false, false);
    let old = store.gap_journal(&h).unwrap().operation;
    assert_eq!(store.pin_source_intent(&old, id), Err(Closed::Conflict));
    assert_eq!(store.check_source_intent(&old, id), Err(Closed::Partial));
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .unwrap();
    for name in [
        "seed_source.reserve",
        ".seed_source.tmp",
        "seed_source.body",
        ".seed_source.receipt.tmp",
        "seed_source.receipt",
        "seed_overlap.reserve",
        ".seed_overlap.tmp",
        "seed_overlap.body",
        ".seed_overlap.receipt.tmp",
        "seed_overlap.receipt",
        "prearchive.reserve",
        ".prearchive.tmp",
        "prearchive.body",
    ] {
        let path = dir.join(name);
        fs::write(&path, []).unwrap();
        assert_eq!(
            store.pin_source_intent(&op, id),
            Err(Closed::Conflict),
            "{name}"
        );
        fs::remove_file(path).unwrap();
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
    }
    symlink("missing", dir.join("prearchive.body")).unwrap();
    assert_eq!(store.pin_source_intent(&op, id), Err(Closed::Conflict));
}

#[test]
fn source_intent_refuses_damaged_or_interrupted_publication() {
    use std::os::unix::fs::symlink;
    let (_root, store, op, dir) = intent_fixture("intent-corrupt");
    let id = Uuid::new_v4();
    store.pin_source_intent(&op, id).unwrap();
    let path = dir.join("source_intent.body");
    let temp = dir.join(".source_intent.tmp");
    let original = fs::read(&path).unwrap();
    let reject = || {
        assert!(store.check_source_intent(&op, id).is_err());
        assert!(store.pin_source_intent(&op, id).is_err());
    };
    for bytes in [vec![], vec![0; 31], vec![0; 32], vec![0; 33]] {
        fs::write(&path, &bytes).unwrap();
        reject();
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
    fs::write(&path, original).unwrap();
    fs::hard_link(&path, &temp).unwrap();
    reject();
    fs::remove_file(&path).unwrap();
    reject();
    assert!(!path.exists());
    fs::rename(&temp, dir.join("other")).unwrap();
    symlink("other", &path).unwrap();
    reject();
}

#[tokio::test]
async fn first_live_certified_replay_requires_both_inputs_and_an_exact_source_receipt() {
    let (_root, store) = setup("first-live-confirm");
    let mut op = crate::budget_sampler::seed::tests::operation();
    op.target = op.source.cp_cursor.origin;
    op.source.cp_cursor.position = Some(Position { txid: 20, seq: 10 });
    let cursor = op.source.frozen_cut;
    let seal = test_seal(&op);
    let publish = |kind, record| {
        let Slot::New(mut file) = store.begin(&op.binding(kind)).unwrap() else {
            panic!("fresh input")
        };
        file.add(&record).unwrap();
        file.publish(cursor).unwrap()
    };
    let source = publish(
        ArtifactKind::SeedSource,
        Record::Source {
            operation: op.clone(),
            cursor,
            snapshot: "live".into(),
            true_hourly: true,
            ordinary: Some(Box::new(seal.clone())),
        },
    );
    assert!(
        store
            .confirm_held(&op, &source, |_| async { panic!("missing overlap") })
            .await
            .is_err()
    );
    let overlap = publish(
        ArtifactKind::SeedOverlap,
        Record::Overlap {
            operation: op.clone(),
            source: source.clone(),
            snapshot: "live".into(),
        },
    );
    let (held, replayed) = store
        .capture_certified(&op, || async { panic!("recaptured live journal") })
        .await
        .unwrap();
    assert_eq!(held.source, source);
    assert_eq!(held.overlap, overlap);
    assert_eq!(replayed, seal);
    for change in 0..3 {
        let mut other = source.clone();
        match change {
            0 => other.receipt_id = Uuid::new_v4(),
            1 => other.envelope.sha256[0] ^= 1,
            _ => other.envelope.cursor.position = None,
        }
        assert_eq!(
            store
                .confirm_held(&op, &other, |_| async { panic!("substituted receipt") })
                .await,
            Err(Closed::Conflict)
        );
    }
}

//! Exercise the real read-only worker and the restore login across a lost
//! reply. Journal inputs and private actor files are fixtures. The Linux
//! actor transport tests exercise peer credentials independently.
use super::{
    CpGapWriter, Database, Digest, Duration, PgPool, Sha256, Uuid, count, id, login, ordinary_seal,
    populated_hours,
};
use metrilark_ingestion::{
    budget_sampler::seed::{
        self, ArtifactKind, Cursor, Operation, QuotaKey, QuotaRow, Receipt, Record, RetainedRow,
        sink_actor::{MIN_FREE_BYTES, SeedStore, SinkConfig},
    },
    journal_readback::{derived_uuid, hex},
};
use metrilark_metering::{
    OriginIdentity,
    restore_capture::{RecoverySeal, recovery_seal},
};
use metrilark_ops::restore::{
    core::adjudication::{ExposureState, ParentHighwater, Position, RecoverySuffix},
    cp_restore::ledger::held::{BeforeArchive, GapPass, send_worker},
    journal::exposure::ExposureSnapshot,
};
use std::{
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::PathBuf,
};
use tokio::{io::AsyncReadExt, net::UnixStream};

struct Files {
    root: PathBuf,
    slot: PathBuf,
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Files {
    fn new(op: &Operation) -> Self {
        let root = std::env::temp_dir().join(format!("held-gap-{}", Uuid::new_v4()));
        let group = root.join(op.target.dataset_id.to_string());
        let slot = group.join(op.operation_id.to_string());
        for path in [&root, &group, &slot] {
            fs::DirBuilder::new().mode(0o700).create(path).unwrap();
        }
        Self { root, slot }
    }
    fn store(&self) -> SeedStore {
        SeedStore::open(
            &SinkConfig {
                root: self.root.canonicalize().unwrap(),
                producer_uid: 50123,
                min_free_bytes: MIN_FREE_BYTES,
            },
            rustix::process::geteuid().as_raw(),
        )
        .unwrap()
    }
    fn save(&self, op: &Operation, kind: ArtifactKind, cut: Cursor, bytes: &[u8]) -> Receipt {
        let name = match kind {
            ArtifactKind::SeedSource => "seed_source",
            ArtifactKind::SeedOverlap => "seed_overlap",
            ArtifactKind::SeedGapActuals => "seed_gap_actuals",
            ArtifactKind::SeedVerification => "seed_verification",
            _ => unreachable!(),
        };
        let sha256: [u8; 32] = Sha256::digest(bytes).into();
        let receipt = Receipt {
            receipt_id: derived_uuid(
                "metrilark-seed-sink-receipt-v1",
                &[&op.operation_id.to_string(), name, &hex(&sha256)],
            ),
            envelope: seed::Envelope {
                binding: op.binding(kind),
                cursor: cut,
                sha256,
                row_count: bytes.iter().filter(|v| **v == b'\n').count() as u64,
                byte_count: bytes.len() as u64,
            },
        };
        let write = |ext: &str, data: &[u8]| {
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(self.slot.join(format!("{name}.{ext}")))
                .unwrap()
                .write_all(data)
                .unwrap();
        };
        write("reserve", &[]);
        write("body", bytes);
        write("receipt", &serde_json::to_vec(&receipt).unwrap());
        receipt
    }
}

fn operation(seal: &RecoverySeal) -> (Operation, ExposureSnapshot) {
    let origin = seed::Origin {
        dataset_id: seal.dataset_id,
        activation_id: seal.activation_id,
        epoch: 1,
    };
    let identity = OriginIdentity {
        dataset_id: seal.dataset_id,
        activation_id: seal.activation_id,
        epoch: 1,
    };
    let cursor = |n| Cursor {
        origin,
        position: Some(seed::Position {
            txid: n,
            seq: n as i64,
        }),
    };
    let frozen_cut = cursor(202);
    let hour = seal.ordinary_until;
    let op = Operation {
        operation_id: id(76),
        target: seed::Origin {
            activation_id: id(88),
            epoch: 2,
            ..origin
        },
        scope: seed::Scope {
            organization: seed::OrganizationScope::One(id(7)),
            from_hour: hour,
            to_hour: hour + Duration::hours(1),
        },
        source: seed::SourceContext {
            cp_cursor: cursor(150),
            ordinary_certificate_id: seal.certificate_id,
            frozen_cut,
            hourly_body: None,
            prior_input_body: None,
        },
    };
    let covered_cut = Some(Position {
        txid: 150,
        seq: 150,
    });
    let mut positions = seed::sink_actor::gap::PositionDigest::default();
    for n in [201, 202] {
        positions.push(cursor(n).position.unwrap());
    }
    let journal = ExposureSnapshot {
        h0_positions: Some(positions.finish()),
        highwater: ParentHighwater {
            state: ExposureState::KnownClear,
            origin: identity.clone(),
            covered_cut,
            qualified_floor_p: Some(hour),
            continuity_id: Some(seal.continuity_id),
        },
        suffix: RecoverySuffix {
            origin: identity,
            after: covered_cut,
            cut: Some(Position {
                txid: 202,
                seq: 202,
            }),
            count: 2,
            min_accepted_at: Some(hour),
            all_hours: true,
        },
        oldest: cursor(201).position,
        h0_hour: Some(hour),
        frozen_cut,
    };
    (op, journal)
}

fn inputs(files: &Files, op: &Operation, seal: &RecoverySeal) -> seed::HeldSource {
    let cursor = op.source.frozen_cut;
    let quota = |source_class, count| QuotaRow {
        key: QuotaKey {
            organization_id: id(7),
            project_id: id(8),
            env_kind: 1,
            source_class,
            bill_class: 1,
            hour: op.scope.from_hour,
        },
        count,
    };
    let bytes = |items: Vec<Record>| {
        items
            .iter()
            .flat_map(|r| seed::encode(r).unwrap())
            .collect::<Vec<_>>()
    };
    let mut records = vec![
        Record::Source {
            operation: op.clone(),
            cursor,
            snapshot: "held".into(),
            true_hourly: true,
            ordinary: Some(Box::new(seal.clone())),
        },
        Record::Quota { row: quota(1, 9) },
        Record::Quota { row: quota(2, 5) },
    ];
    if crate::ledger_comparison::paired() {
        let mut row = quota(1, 4);
        row.key.project_id = id(18);
        records.push(Record::Quota { row });
    }
    let source = files.save(op, ArtifactKind::SeedSource, cursor, &bytes(records));
    let event = |n| Record::Retained {
        row: RetainedRow {
            position: seed::Position {
                txid: n,
                seq: n as i64,
            },
            quota: quota(1, 1),
        },
    };
    let overlap = files.save(
        op,
        ArtifactKind::SeedOverlap,
        cursor,
        &bytes(vec![
            Record::Overlap {
                operation: op.clone(),
                source: source.clone(),
                snapshot: "held".into(),
            },
            event(201),
            event(202),
        ]),
    );
    seed::HeldSource { source, overlap }
}

async fn worker(pool: &PgPool, pass: &GapPass, seal: &RecoverySeal, valid: bool) -> Vec<u8> {
    let (a, mut b) = UnixStream::pair().unwrap();
    let mut bytes = Vec::new();
    let mut challenge = pass.worker_request();
    challenge.original.seal = seal.clone();
    let (sent, read) = tokio::join!(send_worker(a, pool, challenge), b.read_to_end(&mut bytes));
    read.unwrap();
    assert_eq!(sent.is_ok(), valid);
    assert_eq!(!bytes.is_empty(), valid);
    bytes
}

#[tokio::test]
#[ignore = "requires an isolated migrated control plane"]
async fn held_replay_survives_a_lost_reply_and_cannot_swap_keys_or_inputs() {
    let database = Database::new().await;
    let db = &database.admin;
    let req = populated_hours(db).await;
    let writer = login(db, "ledger_writer").await;
    let restore = login(db, "cp_restore").await;
    ordinary_seal(&writer, req.from_hour + Duration::hours(1)).await;
    let seal = recovery_seal(&writer).await.unwrap();
    let (op, journal) = operation(&seal);
    let files = Files::new(&op);
    let held = inputs(&files, &op, &seal);
    let check = |s: &RecoverySeal, j: &ExposureSnapshot| {
        BeforeArchive::check(&op, s, j, &[], &held, id(77))
    };
    let pre = check(&seal, &journal).unwrap();
    let expected = pre.freeze(&files.store()).unwrap();
    assert_eq!(pre.freeze(&files.store()).unwrap(), expected);
    let mut incomplete = journal.clone();
    incomplete.h0_positions = Some([9; 32]);
    assert!(matches!(
        check(&seal, &incomplete).unwrap().freeze(&files.store()),
        Err(seed::Closed::Coverage)
    ));
    let mut ahead = held.clone();
    ahead.source.envelope.cursor.position = Some(seed::Position {
        txid: 203,
        seq: 203,
    });
    ahead.overlap.envelope.cursor = ahead.source.envelope.cursor;
    assert!(BeforeArchive::check(&op, &seal, &journal, &[], &ahead, id(77)).is_err());
    let mut changed = seal.clone();
    changed.snapshot_sha256[0] ^= 1;
    assert!(
        check(&changed, &journal)
            .unwrap()
            .after_archive(&files.store(), expected, None)
            .is_err()
    );
    let mut changed = journal.clone();
    changed.suffix.min_accepted_at = Some(req.from_hour);
    assert!(check(&seal, &changed).is_err());
    changed = journal.clone();
    changed.oldest = op.source.cp_cursor.position;
    assert!(check(&seal, &changed).is_err());
    let pass = pre.after_archive(&files.store(), expected, None).unwrap();
    worker(&restore, &pass, &seal, false).await;
    let bytes = worker(&writer, &pass, &seal, true).await;
    writer.close().await;
    let pin = files.save(
        &op,
        ArtifactKind::SeedGapActuals,
        op.source.cp_cursor,
        &bytes,
    );
    let mut sink = CpGapWriter::new(restore.clone());
    let mut wrong = pin.clone();
    wrong.receipt_id = Uuid::new_v4();
    assert!(pass.apply(&files.store(), &wrong, &mut sink).await.is_err());
    assert_eq!(
        count(db, "SELECT count(*) FROM ledger_restore_gap_operation").await,
        0
    );
    let first = pass.apply(&files.store(), &pin, &mut sink).await.unwrap();
    assert_eq!(first.len(), 2);
    let (reopened, original) = BeforeArchive::resume(&files.store(), &op, expected).unwrap();
    assert_eq!(original, seal);
    let retry = reopened
        .after_archive(&files.store(), expected, None)
        .unwrap();
    let stored = retry
        .capture(&files.store(), |_| async { panic!("no second CP read") })
        .await
        .unwrap();
    assert_eq!(stored, pin);
    assert_eq!(
        retry.apply(&files.store(), &pin, &mut sink).await.unwrap(),
        first
    );
    let values:Vec<(String,i64)>=sqlx::query_as("SELECT source_class,units FROM usage_adjustment WHERE reason='restore_gap' ORDER BY source_class").fetch_all(db).await.unwrap();
    assert_eq!(
        values,
        [("public_browser".into(), 4), ("trusted_server".into(), 5)]
    );
    let header = files.slot.join("prearchive.body");
    let original = fs::read(&header).unwrap();
    fs::write(&header, &original[..original.len() - 1]).unwrap();
    assert!(BeforeArchive::resume(&files.store(), &op, expected).is_err());
    assert!(retry.apply(&files.store(), &pin, &mut sink).await.is_err());
    assert!(
        check(&seal, &journal)
            .unwrap()
            .freeze(&files.store())
            .is_err()
    );
    fs::write(&header, original).unwrap();
    let path = files.slot.join("seed_overlap.body");
    let mut damaged = fs::read(&path).unwrap();
    damaged[1] ^= 1;
    fs::write(&path, damaged).unwrap();
    assert!(retry.apply(&files.store(), &pin, &mut sink).await.is_err());
    assert_eq!(
        count(db, "SELECT count(*) FROM ledger_restore_gap_operation").await,
        2
    );
    restore.close().await;
}

#[path = "archive_resume.rs"]
mod archive_resume;

#[tokio::test]
#[ignore = "requires an isolated migrated control plane"]
async fn prearchive_worker_sends_only_a_matching_live_certificate() {
    use seed::sink_actor::certified;
    let database = Database::new().await;
    let db = &database.admin;
    let req = populated_hours(db).await;
    let writer = login(db, "ledger_writer").await;
    let restore = login(db, "cp_restore").await;
    ordinary_seal(&writer, req.from_hour + Duration::hours(1)).await;
    let seal = recovery_seal(&writer).await.unwrap();
    let (op, _) = operation(&seal);
    let mut wrong = op.clone();
    wrong.source.ordinary_certificate_id = Uuid::new_v4();
    for (pool, challenge, allowed) in [
        (&writer, &op, true),
        (&restore, &op, false),
        (&writer, &wrong, false),
    ] {
        let (a, mut b) = UnixStream::pair().unwrap();
        let mut bytes = Vec::new();
        let (sent, read) = tokio::join!(
            certified::send_worker(a, pool, challenge),
            b.read_to_end(&mut bytes)
        );
        read.unwrap();
        assert_eq!(sent.is_ok(), allowed);
        if allowed {
            let frame: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(frame["operation"], serde_json::json!(op));
            let original: RecoverySeal = serde_json::from_value(frame["seal"].clone()).unwrap();
            assert_eq!(original.certificate_id, seal.certificate_id);
            assert_eq!(original.cursor, seal.cursor);
            assert_ne!(original.snapshot_sha256, [0; 32]);
        } else {
            assert!(bytes.is_empty());
        }
    }
    writer.close().await;
    restore.close().await;
}

#[path = "audit.rs"]
mod audit;

#[path = "remote.rs"]
mod remote;

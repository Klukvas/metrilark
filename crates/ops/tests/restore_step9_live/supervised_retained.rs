//! Read both certified inputs over the supervised sockets, then reopen
//! from another process with only the original independent audit record.
use super::*;
use metrilark_metering::{CycleOutcome, CyclePools};
use metrilark_ops::restore::journal::exposure::{self, ExposureSnapshot};
use std::os::unix::fs::MetadataExt;

#[derive(Serialize, Deserialize)]
struct Challenge {
    op: Operation,
    journal: ExposureSnapshot,
    pause: Uuid,
    pin: Option<[u8; 32]>,
}

pub(super) struct Audit(PathBuf);

fn path(slot: Uuid) -> PathBuf {
    PathBuf::from("/tmp").join(format!("{slot}.retained"))
}

fn root(slot: Uuid) -> PathBuf {
    PathBuf::from("/vault").join(slot.to_string())
}

async fn snapshot(op: &Operation) -> ExposureSnapshot {
    let observer = PgPool::connect_with(fixture::options(
        "metrilark_journal",
        "failover",
        5444,
        "PAIR_OBSERVER",
    ))
    .await
    .unwrap();
    let result = exposure::snapshot(&observer, op.target).await.unwrap();
    observer.close().await;
    result
}

pub(super) async fn account(
    writer: &PgPool,
    request: &HourlyEvidenceRequest,
) -> restore_capture::Capture {
    let capture = async || restore_capture::capture(writer, request).await.unwrap();
    let before = capture().await;
    assert_eq!(before.cut, Some((150, 150)));
    let mut expected = before.rows.clone();
    assert_eq!(expected.len(), 2);
    for (key, units) in &mut expected {
        match key.source.as_str() {
            "public_browser" => {
                assert_eq!(units.open, 7);
                units.open += 2;
            }
            "trusted_server" => assert_eq!(units.open, 5),
            _ => panic!("unexpected source"),
        }
    }
    let mut digest = None;
    for (i, outcome) in [CycleOutcome::Applied, CycleOutcome::CaughtUp]
        .into_iter()
        .enumerate()
    {
        let pools = CyclePools {
            control: writer.clone(),
            journal: PgPool::connect_with(fixture::options(
                "metrilark_journal",
                "ledger_journal",
                5444,
                "PAIR_LEDGER_JOURNAL",
            ))
            .await
            .unwrap(),
        };
        assert_eq!(Box::pin(pools.run_once()).await.unwrap(), outcome);
        let (position, seq, history): (String, i64, i64) = sqlx::query_as(
            "SELECT txid::text,seq,(SELECT count(*) FROM journal.ledger_position_history) FROM journal.ledger_position WHERE singleton"
        ).fetch_one(&pools.journal).await.unwrap();
        assert_eq!(
            (position.as_str(), seq, history),
            ("202", 202, i as i64 + 1)
        );
        pools.journal.close().await;
        let current = capture().await;
        assert_eq!(current.cut, Some((202, 202)));
        assert_eq!(current.rows, expected);
        assert_eq!(*digest.get_or_insert(current.digest), current.digest);
    }
    let result = capture().await;
    assert_eq!(Some(result.digest), digest);
    result
}

pub(super) async fn capture(db: &str, operation: &Operation) -> Audit {
    let mut op = operation.clone();
    op.operation_id = Uuid::new_v4();
    let journal = snapshot(&op).await;
    assert_eq!(journal.oldest.unwrap().seq, 139);
    assert_eq!(journal.frozen_cut, op.source.frozen_cut);
    let mut challenge = Challenge {
        op,
        journal,
        pause: Uuid::new_v4(),
        pin: None,
    };
    let slot = challenge.op.operation_id;
    challenge.pin = launch(db, &challenge, "first").await;
    assert_ne!(challenge.pin.unwrap(), [0; 32]);
    let audit = path(slot);
    let mut record = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&audit)
        .unwrap();
    serde_json::to_writer(&mut record, &challenge).unwrap();
    record.sync_all().unwrap();
    drop(record);
    let audit = Audit(audit);
    audit.reopen(db, "repeat").await;
    audit
}

impl Audit {
    pub(super) async fn reopen(&self, db: &str, case: &str) {
        let saved = fs::read(&self.0).unwrap();
        let challenge: Challenge = serde_json::from_slice(&saved).unwrap();
        assert_eq!(snapshot(&challenge.op).await, challenge.journal);
        let result = launch(db, &challenge, case).await;
        assert_eq!(
            result,
            if case == "regressed" {
                None
            } else {
                challenge.pin
            }
        );
        assert_eq!(fs::read(&self.0).unwrap(), saved);
    }
}

pub(crate) async fn audited(
    db: &str,
    op: &Operation,
    journal: ExposureSnapshot,
    pause: Uuid,
    pin: Option<[u8; 32]>,
) -> Option<[u8; 32]> {
    assert_eq!(env::var("PAIR_FIXTURE").as_deref(), Ok("linux-retained-v1"));
    assert!(rustix::process::geteuid().is_root());
    assert_eq!(journal.oldest.unwrap().seq, 148);
    let challenge = Challenge {
        op: op.clone(),
        journal,
        pause,
        pin,
    };
    Box::pin(launch(db, &challenge, "audited")).await
}

async fn launch(db: &str, challenge: &Challenge, case: &str) -> Option<[u8; 32]> {
    let run = Uuid::new_v4();
    let binding = challenge.op.binding(ArtifactKind::SeedSource);
    let plan = if challenge.pin.is_none() {
        Plan::BeforeArchive
    } else {
        Plan::ConfirmOnly
    };
    let listener = Direct::listen().unwrap();
    // A private reply descriptor avoids a shared result file. It carries
    // only this fixture's outcome, never the audit commitment.
    let (parent, reply) = std::os::unix::net::UnixStream::pair().unwrap();
    let owner = ACTOR;
    let process = child(run, case, "retained", owner)
        .stdin(std::process::Stdio::from(std::os::fd::OwnedFd::from(reply)))
        .env("PAIR_ORIGINAL", serde_json::to_string(challenge).unwrap())
        .spawn()
        .unwrap();
    let mut called = Vec::new();
    let result = listener
        .supervise(process, owner, JOURNAL)
        .run(&binding, plan, |program| {
            called.push(program);
            producer(run, case, program, db)
        })
        .await;
    if env::var("PAIR_CLI").as_deref() == Ok("yes") && case == "regressed" {
        assert_eq!(result, Err(Closed::Session));
    } else {
        result.unwrap();
    }
    if challenge.pin.is_some() {
        assert_eq!(called, [Program::JournalConfirm]);
    } else {
        assert_eq!(
            called,
            [
                Program::WorkerSeal,
                Program::JournalHold,
                Program::JournalConfirm
            ]
        );
    }
    parent
        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .unwrap();
    let mut bytes = Vec::new();
    std::io::Read::take(parent, 256)
        .read_to_end(&mut bytes)
        .unwrap();
    let reply = serde_json::from_slice(&bytes).unwrap();
    // Counted by restore_services_live.py, as in supervised.rs `launch`.
    use std::io::Write as _;
    writeln!(std::io::stdout().lock(), "retained launch {case} passed").unwrap();
    reply
}

fn inventory(slot: &std::path::Path) -> BTreeMap<std::ffi::OsString, (u64, Vec<u8>)> {
    fs::read_dir(slot)
        .unwrap()
        .map(|item| {
            let entry = item.unwrap();
            (
                entry.file_name(),
                (
                    entry.metadata().unwrap().ino(),
                    fs::read(entry.path()).unwrap(),
                ),
            )
        })
        .collect()
}

pub(super) async fn actor(case: &str) {
    for name in [
        PASSWORD,
        JOURNAL_PASSWORD,
        WRITER_PASSWORD,
        "PAIR_OBSERVER",
        "PAIR_LEDGER_JOURNAL",
        "PAIR_ADMIN",
        "METRILARK__CONTROL_DB__PASSWORD",
    ] {
        assert!(env::var(name).is_err());
    }
    let Challenge {
        op,
        pause,
        journal,
        pin,
    } = serde_json::from_str(&env::var("PAIR_ORIGINAL").unwrap()).unwrap();
    let owner = rustix::process::geteuid().as_raw();
    assert_eq!(owner, ACTOR);
    let root = root(op.operation_id);
    if pin.is_none() {
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    } else if case != "audited" {
        assert_eq!(
            fs::File::open(path(op.operation_id)).unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
    }
    let slot = root
        .join(op.target.dataset_id.to_string())
        .join(op.operation_id.to_string());
    let store = SeedStore::open(
        &SinkConfig {
            root,
            producer_uid: JOURNAL,
            min_free_bytes: MIN_FREE_BYTES,
        },
        owner,
    )
    .unwrap();
    let answer = if let Some(expected) = pin {
        let original = inventory(&slot);
        assert_eq!(store.source_plan(&op).unwrap(), Plan::ConfirmOnly);
        let confirm = Activation::direct(&store, Phase::Confirm).await.unwrap();
        let result = Box::pin(services::reopen_retained_source(
            &store, &op, &journal, pause, expected, confirm,
        ))
        .await;
        assert_eq!(inventory(&slot), original);
        if case == "regressed" {
            assert!(matches!(result, Err(Closed::Session)));
            None
        } else {
            let body = result.unwrap().body.unwrap();
            assert_eq!(
                body.to_cut,
                Some(Position {
                    txid: 202,
                    seq: 202
                })
            );
            assert_eq!(body.from_cut, None);
            assert_eq!(
                (body.from_hour, body.to_hour),
                (op.scope.from_hour, op.scope.to_hour)
            );
            if case == "audited" {
                assert_eq!(body.rows.len(), 1);
                assert_eq!(body.rows[0].source_class, "public_browser");
                assert_eq!(body.rows[0].billable, 5);
                Some(body.sha256)
            } else {
                assert_eq!(body.rows.len(), 2);
                for (row, (kind, units)) in body
                    .rows
                    .iter()
                    .zip([("public_browser", 9), ("trusted_server", 5)])
                {
                    assert_eq!((row.organization_id, row.project_id), (id(7), id(8)));
                    assert_eq!(row.hour_utc, op.scope.from_hour);
                    assert_eq!(row.env_kind, "production");
                    assert_eq!(row.source_class, kind);
                    assert_eq!((row.billable, row.diagnostic), (units, 0));
                }
                Some(expected)
            }
        }
    } else {
        assert_eq!(store.source_plan(&op).unwrap(), Plan::BeforeArchive);
        store.pin_source_intent(&op, pause).unwrap();
        let source = Activation::direct(&store, Phase::Source).await.unwrap();
        let confirm = Activation::direct(&store, Phase::Confirm).await.unwrap();
        let key = Box::pin(services::capture_retained_source(
            &store, &op, &journal, pause, source, confirm,
        ))
        .await
        .unwrap();
        let (_, input) = store.retained_journal(&op).unwrap();
        assert_eq!(input.retained.values().sum::<i64>(), 2);
        assert_eq!(
            input.counts.values().sum::<i64>(),
            if case == "audited" { 5 } else { 14 }
        );
        assert_ne!(key, [0; 32]);
        (case != "audited").then_some(key)
    };
    let mut reply = metrilark_ingestion::actor_socket::stdin_socket().unwrap();
    reply.set_nonblocking(false).unwrap();
    serde_json::to_writer(&mut reply, &answer).unwrap();
}

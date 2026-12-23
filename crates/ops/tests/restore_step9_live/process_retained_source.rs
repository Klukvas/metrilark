//! The isolated Linux case uses independent producer processes. Other
//! hosts supply fixture frames to the same store and operator checks.
use super::super::hours::pair::supervised::retained::audited;
use super::*;
use metrilark_metering::HourlyEvidenceRequest;
use metrilark_ops::restore::{journal::exposure, verify::ledger::transport::RetainedHours};

pub(super) struct Saved {
    files: Files,
    separate: Option<String>,
    pause: Uuid,
}

pub(super) async fn save(
    op: &Operation,
    pause: Uuid,
    writer: &PgPool,
    journal: &PgPool,
    baseline: &seed::LiveBaseline,
    request: &HourlyEvidenceRequest,
) -> Saved {
    if env::var("PAIR_FIXTURE").as_deref() == Ok("linux-retained-v1") {
        let database: String = sqlx::query_scalar("SELECT current_database()::text")
            .fetch_one(writer)
            .await
            .unwrap();
        let snapshot = exposure::snapshot(journal, op.target).await.unwrap();
        let root = if commit::installed() {
            PathBuf::from("/held/retained")
        } else {
            PathBuf::from("/vault").join(op.operation_id.to_string())
        };
        assert!(!root.exists());
        if commit::installed() {
            commit::register(writer, op).await;
            let link = session::Link::open().await;
            let capture = async || Box::pin(session::request(op, &snapshot, pause, None)).await;
            // The supervisor must check the complete plan before reservation.
            session::registration_loads(op, &snapshot, pause).await;
            assert!(capture().await.is_err());
            assert!(fs::read_dir(&root).unwrap().next().is_none());
            commit::exchange("sampler").await;
            let link = if let Some(link) = link {
                let ready = link.interrupt(op, &snapshot, pause, None).await;
                assert!(fs::read_dir(&root).unwrap().next().is_none());
                Some(ready)
            } else {
                None
            };
            assert_eq!(capture().await.unwrap(), None);
            let before = commit::inventory(&root, op);
            assert!(!before.is_empty());
            assert!(capture().await.is_err());
            assert_eq!(before, commit::inventory(&root, op));
            if let Some(link) = link {
                link.close().await;
            }
        } else {
            let original = Box::pin(audited(&database, op, snapshot, pause, None)).await;
            assert!(original.is_none());
        }
        let slot = root
            .join(op.target.dataset_id.to_string())
            .join(op.operation_id.to_string());
        return Saved {
            files: Files { root, slot },
            pause,
            separate: Some(database),
        };
    }
    let files = Files::new(op);
    let store = files.store();
    store.pin_source_intent(op, pause).unwrap();
    let status = store
        .pin_live(op.operation_id, op.target, baseline)
        .unwrap();
    let sampler = live::Fixture::test_sampler();
    let cursor = op.source.frozen_cut;
    let (counts, window) = baseline
        .read_exact_hours(
            &sampler,
            &op.binding(ArtifactKind::SeedVerification),
            cursor,
            status,
        )
        .await
        .unwrap();
    let snapshot = exposure::snapshot(journal, op.target).await.unwrap();
    let pin = || RetainedHours::first_pin(&store, op, pause, &snapshot, request, &window);
    assert!(pin().is_err());
    let seal = recovery_seal(writer).await.unwrap();
    assert_eq!(counts.len(), 1);
    let (key, &units) = counts.first_key_value().unwrap();
    assert_eq!(units, 5);
    let bytes = |records: Vec<Record>| {
        records
            .iter()
            .flat_map(|r| seed::encode(r).unwrap())
            .collect::<Vec<_>>()
    };
    let source = files.save(
        op,
        ArtifactKind::SeedSource,
        cursor,
        &bytes(vec![
            Record::Source {
                operation: op.clone(),
                cursor,
                snapshot: "retained".into(),
                true_hourly: true,
                ordinary: Some(Box::new(seal)),
            },
            Record::Quota {
                row: QuotaRow {
                    key: key.clone(),
                    count: units,
                },
            },
        ]),
    );
    assert!(pin().is_err());
    let event = |n| Record::Retained {
        row: RetainedRow {
            position: seed::Position {
                txid: n,
                seq: n as i64,
            },
            quota: QuotaRow {
                key: key.clone(),
                count: 1,
            },
        },
    };
    files.save(
        op,
        ArtifactKind::SeedOverlap,
        cursor,
        &bytes(vec![
            Record::Overlap {
                operation: op.clone(),
                source,
                snapshot: "retained".into(),
            },
            event(201),
            event(202),
        ]),
    );
    let mut wrong = snapshot.clone();
    wrong.oldest = Some(seed::Position {
        txid: 201,
        seq: 201,
    });
    assert!(RetainedHours::first_pin(&store, op, pause, &wrong, request, &window).is_err());
    let mut wrong = snapshot.clone();
    wrong.highwater.continuity_id = Some(Uuid::new_v4());
    assert!(RetainedHours::first_pin(&store, op, pause, &wrong, request, &window).is_err());
    let mut other = request.clone();
    other.operation_id = Uuid::new_v4();
    assert!(RetainedHours::first_pin(&store, op, pause, &snapshot, &other, &window).is_err());
    let original = pin().unwrap();
    assert_eq!(original, pin().unwrap());
    Saved {
        files,
        pause,
        separate: None,
    }
}

impl Saved {
    pub(super) fn local_root(&self) -> Option<&std::path::Path> {
        self.separate.is_none().then_some(self.files.root.as_path())
    }

    pub(super) async fn pin(
        &self,
        cp: &Failover,
        op: &Operation,
        journal: &PgPool,
    ) -> Result<(), metrilark_ops::restore::cp_failover::FailoverError> {
        if self.separate.is_some() && commit::installed() {
            return Box::pin(super::pins::registered(cp, op, journal)).await;
        }
        if self.separate.is_some() {
            return Box::pin(commit::remote(cp, op, journal, "normal")).await;
        }
        Box::pin(super::pins::source(cp, &self.files.store(), op, journal)).await
    }

    pub(super) async fn restart(
        &self,
        op: &Operation,
        journal: &PgPool,
        pin: [u8; 32],
    ) -> [u8; 32] {
        let snapshot = exposure::snapshot(journal, op.target).await.unwrap();
        if self.separate.is_some() && commit::installed() {
            let original = commit::inventory(&self.files.root, op);
            let link = session::Link::open().await;
            let confirm = async |expected| {
                Box::pin(session::request(op, &snapshot, self.pause, Some(expected))).await
            };
            commit::exchange("offline").await;
            session::registration_loads(op, &snapshot, self.pause).await;
            assert!(confirm(pin).await.is_err());
            assert_eq!(original, commit::inventory(&self.files.root, op));
            commit::exchange("online").await;
            let mut other = pin;
            other[0] ^= 1;
            session::registration_loads(op, &snapshot, self.pause).await;
            assert!(confirm(other).await.is_err());
            let link = if let Some(link) = link {
                let ready = link.interrupt(op, &snapshot, self.pause, Some(pin)).await;
                assert_eq!(original, commit::inventory(&self.files.root, op));
                Some(ready)
            } else {
                None
            };
            let digest = confirm(pin).await.unwrap().unwrap();
            if let Some(link) = link {
                link.close().await;
                writeln!(std::io::stdout().lock(), "retained OpenSSH restart passed").unwrap();
            }
            assert_eq!(original, commit::inventory(&self.files.root, op));
            writeln!(
                std::io::stdout().lock(),
                "installed journal-only retry passed"
            )
            .unwrap();
            return digest;
        }
        if let Some(db) = &self.separate {
            return Box::pin(audited(db, op, snapshot, self.pause, Some(pin)))
                .await
                .unwrap();
        }
        let mut child = Command::new(env::current_exe().unwrap());
        child
            .current_dir(&self.files.root)
            .env_clear()
            .env(MODE, "retained-read")
            .args(["--ignored", "--exact", TEST, "--nocapture"])
            .stdin(std::process::Stdio::piped());
        live::forward(&mut child);
        let mut process = child.spawn().unwrap();
        serde_json::to_writer(
            process.stdin.take().unwrap(),
            &(op, self.pause, snapshot, pin),
        )
        .unwrap();
        assert!(process.wait().unwrap().success());
        fs::read(self.files.root.join("digest"))
            .unwrap()
            .try_into()
            .unwrap()
    }
}

pub(in super::super) async fn reopen() {
    let (op, pause, snapshot, expected): (Operation, Uuid, ExposureSnapshot, [u8; 32]) =
        serde_json::from_reader(std::io::stdin().lock()).unwrap();
    let root = env::current_dir().unwrap();
    let store = SeedStore::open(
        &SinkConfig {
            root: root.clone(),
            producer_uid: 50123,
            min_free_bytes: MIN_FREE_BYTES,
        },
        rustix::process::geteuid().as_raw(),
    )
    .unwrap();
    let status = op
        .live_window_reference(op.source.frozen_cut)
        .unwrap()
        .unwrap();
    let baseline = store.read_live(op.operation_id, op.target, status).unwrap();
    let window = baseline
        .confirm(
            &live::Fixture::test_sampler(),
            op.operation_id,
            op.target,
            status,
        )
        .await
        .unwrap();
    let mut request = crate::hours_request();
    request.operation_id = op.operation_id;
    request.from_hour = op.scope.from_hour;
    request.to_hour = op.scope.to_hour;
    let read =
        |key, pin| RetainedHours::reopen(&store, &op, key, &snapshot, &request, &window, pin);
    let mut bad = expected;
    bad[0] ^= 1;
    assert!(read(pause, bad).is_err());
    assert!(read(Uuid::new_v4(), expected).is_err());
    let original = read(pause, expected).unwrap();
    let slot = root
        .join(op.target.dataset_id.to_string())
        .join(op.operation_id.to_string());
    for name in [
        "seed_source.body",
        "seed_overlap.receipt",
        "window.body",
        "source_intent.body",
    ] {
        let path = slot.join(name);
        let saved = slot.join("removed");
        fs::rename(&path, &saved).unwrap();
        assert!(read(pause, expected).is_err());
        assert!(!path.exists());
        fs::rename(saved, path).unwrap();
    }
    assert_eq!(read(pause, expected).unwrap(), original);
    fs::write(root.join("digest"), original.body.unwrap().sha256).unwrap();
}

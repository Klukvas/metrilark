//! Only the two disposable observer logins reach the committing process.
//! The parent keeps the databases and the actor files across both exits.
use super::*;
use crate::{PgConnectOptions, PgPoolOptions};
use metrilark_ops::restore::{
    cp_failover::FailoverError,
    services::{RetainedListener, RetainedReader},
};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

pub(in super::super) const AUDIT: &str = "METRILARK_TEST_STEP9_AUDIT_PASSWORD";
pub(in super::super) const OBSERVER: &str = "METRILARK_TEST_STEP9_OBSERVER_PASSWORD";
const EXIT_BEFORE_REPLY: i32 = 73;

pub(super) fn inventory(
    root: &Path,
    op: &Operation,
) -> BTreeMap<std::ffi::OsString, (u64, Vec<u8>)> {
    let dir = root
        .join(op.target.dataset_id.to_string())
        .join(op.operation_id.to_string());
    fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let entry = e.unwrap();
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

pub(super) async fn run(
    db: &PgPool,
    journal: &PgPool,
    op: &Operation,
    root: Option<&Path>,
    interrupt: bool,
) {
    let name = async |pool: &PgPool| -> String {
        sqlx::query_scalar("SELECT current_database()::text")
            .fetch_one(pool)
            .await
            .unwrap()
    };
    let before = root.map(|path| inventory(path, op));
    if let Some(files) = &before {
        assert!(!files.is_empty());
    }
    let control = (name(db).await, db.connect_options().get_port());
    let events = (name(journal).await, journal.connect_options().get_port());
    let mut child = tokio::process::Command::new(env::current_exe().unwrap());
    child
        .kill_on_drop(true)
        .current_dir(root.unwrap_or(Path::new("/")))
        .env_clear()
        .env(MODE, "retained-commit")
        .args(["--ignored", "--exact", TEST, "--nocapture"])
        .stdout(std::process::Stdio::piped())
        .stdin(std::process::Stdio::piped());
    if installed() {
        child.env("PAIR_INSTALLED", "yes");
    }
    let remote = session::enabled();
    let refuse = remote && fs::exists("audit-fault").unwrap();
    let interrupted_phase = refuse.then(|| fs::read_to_string("audit-fault").unwrap_or_default());
    let calls = || fs::metadata(reader::SESSION_CALLS).unwrap().len();
    let previous = remote.then(calls);
    if remote {
        child
            .uid(22006)
            .gid(22006)
            .current_dir("/usr/local/bin/restore-operator")
            .env("PATH", "/usr/local/bin/restore-operator")
            .env("METRILARK__ENV", "test");
    }
    for key in [AUDIT, OBSERVER] {
        child.env(key, env::var_os(key).unwrap());
    }
    let mut process = child.spawn().unwrap();
    use tokio::io::AsyncWriteExt;
    let message = serde_json::to_vec(&(control, events, op, interrupt, root.is_none())).unwrap();
    process
        .stdin
        .take()
        .unwrap()
        .write_all(&message)
        .await
        .unwrap();
    let result = process.wait_with_output().await.unwrap();
    if let Some(n) = previous {
        assert_eq!(calls(), n + 1);
    }
    if refuse {
        assert_eq!(result.status.code(), Some(74));
        assert!(
            fs::exists("audit-interrupted").unwrap(),
            "audit phase {interrupted_phase:?}: audit-interrupted is missing; audit-fault still exists: {}",
            fs::exists("audit-fault").unwrap()
        );
        fs::remove_file("audit-interrupted").unwrap();
        return;
    }
    assert_eq!(
        result.status.code(),
        Some(if interrupt { EXIT_BEFORE_REPLY } else { 0 })
    );
    let output = String::from_utf8(result.stdout).unwrap();
    assert_eq!(
        output.matches("commit-reply-ok").count(),
        usize::from(!interrupt)
    );
    assert_eq!(before, root.map(|path| inventory(path, op)));
}

type EndpointDb = (String, u16);
pub(in super::super) async fn child() {
    assert!(crate::variable("PASSWORD").is_none());
    assert!(env::var_os(live::PASSWORD).is_none());
    let (control, events, op, interrupt, separate): (
        EndpointDb,
        EndpointDb,
        Operation,
        bool,
        bool,
    ) = serde_json::from_reader(std::io::stdin().lock()).unwrap();
    let (cp, journal) = observers(control, events).await;
    if installed() {
        assert!(separate);
        if env::var("METRILARK__ENV").as_deref() == Ok("test") {
            assert_eq!(rustix::process::geteuid().as_raw(), 22006);
            let nodes = metrilark_ops::host::recovery::registered_readers().unwrap();
            if let Err(refusal) = Box::pin(super::pins::remote(&cp, &nodes, &op, &journal)).await {
                // Exit code 74 means the intended refusal; a build without
                // `test-hooks` must not produce it.
                assert_ne!(refusal, super::pins::ABSENT);
                // `FailoverError` holds only a static code, never a statement.
                eprintln!("retained commit: operator refused: {refusal:?}");
                std::process::exit(74);
            }
        } else {
            Box::pin(super::pins::registered(&cp, &op, &journal))
                .await
                .unwrap();
        }
    } else if separate {
        Box::pin(remote(&cp, &op, &journal, "normal"))
            .await
            .unwrap();
    } else {
        let store = SeedStore::open(
            &SinkConfig {
                root: env::current_dir().unwrap(),
                producer_uid: 50123,
                min_free_bytes: MIN_FREE_BYTES,
            },
            rustix::process::geteuid().as_raw(),
        )
        .unwrap();
        Box::pin(super::pins::source(&cp, &store, &op, &journal))
            .await
            .unwrap();
    }
    if interrupt {
        // COMMIT returned to the local operator. The caller gets no ack.
        std::process::exit(EXIT_BEFORE_REPLY);
    }
    writeln!(std::io::stdout().lock(), "commit-reply-ok").unwrap();
}

const OWNER: u32 = 22000;
const FAULT: &str = "METRILARK_TEST_RETAINED_FAULT";
const ID: &str = "METRILARK_TEST_RETAINED_ID";

pub(super) async fn remote(
    cp: &Failover,
    op: &Operation,
    journal: &PgPool,
    case: &str,
) -> Result<(), FailoverError> {
    let listener = RetainedListener::bind().unwrap();
    let mut launch = tokio::process::Command::new(env::current_exe().unwrap());
    launch
        .kill_on_drop(true)
        .env_clear()
        .current_dir("/")
        .gid(OWNER)
        .uid(OWNER)
        .env(MODE, "retained-owner")
        .env(ID, op.operation_id.to_string())
        .env(FAULT, case)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .args(["--ignored", "--exact", TEST, "--nocapture"]);
    let mut child = launch.spawn().unwrap();
    let mut output = child.stdout.take().unwrap();
    if case == "wrong-process" {
        // Both children have the registered account. Only the child
        // assigned to this exchange may speak for the store.
        let assigned = launch.env(FAULT, "wait-for-close").spawn().unwrap();
        assert_ne!(child.id(), assigned.id());
        assert!(listener.accept(assigned, OWNER).await.is_err());
        assert!(child.wait().await.unwrap().success());
        let mut message = String::new();
        output.read_to_string(&mut message).await.unwrap();
        assert!(message.contains("fault-observed=wrong-process"));
        return Err(FailoverError("fixture_peer_refused"));
    }
    let expected = if case == "wrong-account" {
        OWNER + 1
    } else {
        OWNER
    };
    let actor = listener.accept(child, expected).await;
    if case == "wrong-account" {
        assert!(actor.is_err());
        return Err(FailoverError("fixture_peer_refused"));
    }
    let result = Box::pin(super::pins::actor(cp, actor.unwrap(), op, journal)).await;
    if case != "normal" {
        // A setup failure must not pass as the intended interruption.
        let mut message = String::new();
        output.read_to_string(&mut message).await.unwrap();
        assert!(
            message.contains(&format!("fault-observed={case}")),
            "{message}"
        );
    }
    result
}

pub(in super::super) async fn owner() {
    assert_eq!(rustix::process::geteuid().as_raw(), OWNER);
    for name in [
        AUDIT,
        OBSERVER,
        live::PASSWORD,
        "PAIR_WRITER_PASSWORD",
        "PAIR_LEDGER_JOURNAL",
        "METRILARK__CONTROL_DB__PASSWORD",
    ] {
        assert!(env::var_os(name).is_none());
    }
    let id = Uuid::parse_str(&env::var(ID).unwrap()).unwrap();
    let case = env::var(FAULT).unwrap();
    if case == "wait-for-close" {
        tokio::time::sleep(std::time::Duration::from_secs(8)).await;
        panic!("child was not released");
    }
    let root = PathBuf::from("/vault").join(id.to_string());
    let store = SeedStore::open(
        &SinkConfig {
            root: root.clone(),
            producer_uid: 22002,
            min_free_bytes: MIN_FREE_BYTES,
        },
        OWNER,
    )
    .unwrap();
    let observed = || writeln!(std::io::stdout().lock(), "fault-observed={case}").unwrap();
    let expected = if case == "different-operation" {
        Uuid::new_v4()
    } else {
        id
    };
    let Ok(reader) = Box::pin(RetainedReader::begin(&store, expected)).await else {
        if matches!(case.as_str(), "different-operation" | "wrong-process") {
            observed();
            return;
        }
        // A rejected CP history may close before sending a request.
        assert_eq!(case, "normal");
        return;
    };
    match case.as_str() {
        "disconnect" => observed(),
        "missing" => {
            let slot = root.join(crate::id(0x51).to_string()).join(id.to_string());
            let file = slot.join("window.body");
            let saved = slot.join("window.hidden");
            fs::rename(&file, &saved).unwrap();
            let result = Box::pin(reader.finish()).await;
            fs::rename(&saved, &file).unwrap();
            assert!(result.is_err());
            observed();
        }
        "changed" => {
            let slot = root.join(crate::id(0x51).to_string()).join(id.to_string());
            let file = slot.join("seed_source.body");
            let original = fs::read(&file).unwrap();
            let mut changed = original.clone();
            let last = changed.last_mut().unwrap();
            *last ^= 1;
            fs::write(&file, &changed).unwrap();
            let result = Box::pin(reader.finish()).await;
            fs::write(&file, &original).unwrap();
            assert!(result.is_err());
            observed();
        }
        "failed-exit" => {
            Box::pin(reader.finish()).await.unwrap();
            observed();
            std::process::exit(76);
        }
        "normal" => {
            // A conflicting audit receipt cancels the second request.
            if Box::pin(reader.finish()).await.is_err() {
                std::process::exit(77);
            }
        }
        _ => panic!("unsupported case"),
    }
}

pub(in super::super) fn installed() -> bool {
    env::var("PAIR_INSTALLED").as_deref() == Ok("yes")
}

pub(in super::super) async fn exchange(stage: &str) {
    fs::write(format!("retained-{stage}.ready"), "ready").unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(12), async {
        while !fs::exists(format!("retained-{stage}.done")).unwrap() {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
}

pub(super) async fn register(db: &PgPool, op: &Operation) {
    use metrilark_ops::restore::core::host_record::HostRecord;
    let database: String = sqlx::query_scalar("SELECT current_database()::text")
        .fetch_one(db)
        .await
        .unwrap();
    let registration = json!({
        // The harness gives the sampler's secret to 22002:22002.
        "version":2,"slot":"slot_a","environment":"test",
        "sampler_uid":22002,"sampler_gid":22002,
        "ledger":{"host":"127.0.0.1","port":5432,"database":database},
        "sampler":{"host":"127.0.0.1","port":5444,"database":env::var("METRILARK_TEST_STEP9_DATABASE").unwrap()}
    });
    fs::write("registration", serde_json::to_vec(&registration).unwrap()).unwrap();
    let record = |volume| {
        HostRecord::bootstrap(
            op.target.dataset_id,
            volume,
            op.target.activation_id,
            &hex(&[7; 32]),
        )
        .encode()
    };
    fs::write("active", record(crate::id(77))).unwrap();
    fs::write("other", record(Uuid::new_v4())).unwrap();
    exchange("capture").await;
}

pub(super) async fn installation(
    db: &PgPool,
    cp: &Failover,
    op: &Operation,
    journal: &PgPool,
    pause: Uuid,
) {
    use metrilark_ops::restore::journal::exposure;
    let snapshot = exposure::snapshot(journal, op.target).await.unwrap();
    for stage in ["absent", "wrong-volume", "incomplete"] {
        exchange(stage).await;
        // Only "absent" may refuse for want of a registration; the other
        // stages must refuse for their own reason with it loaded.
        if stage == "absent" {
            assert_eq!(
                super::session::wrong_volume(op, &snapshot, pause).await,
                Err(seed::Closed::Session)
            );
        } else {
            super::session::registration_loads(op, &snapshot, pause).await;
        }
        // A build without `test-hooks` refuses every pin; that refusal must
        // not count as the installed reader rejecting this stage.
        let refusal = Box::pin(super::pins::registered(cp, op, journal))
            .await
            .unwrap_err();
        assert_ne!(refusal, super::pins::ABSENT, "stage {stage}");
        assert_eq!(
            count(
                db,
                "SELECT count(*) FROM operator_event WHERE details->>'step'='9.retained'"
            )
            .await,
            0
        );
    }
    exchange("restored").await;
    writeln!(std::io::stdout().lock(), "installed reader refusals passed").unwrap();
}

pub(super) async fn observers(control: EndpointDb, events: EndpointDb) -> (Failover, PgPool) {
    assert!(control.0.starts_with("salt_rotator_billing_"));
    assert!(events.0.starts_with("step9_"));
    let pool = async |db: EndpointDb, user: &str, password: &str| {
        PgPoolOptions::new()
            .max_connections(2)
            .connect_with(
                PgConnectOptions::new_without_pgpass()
                    .host("127.0.0.1")
                    .port(db.1)
                    .username(user)
                    .database(&db.0)
                    .password(&env::var(password).unwrap()),
            )
            .await
            .unwrap()
    };
    let cp = Failover::new(pool(control, "cp_failover", AUDIT).await);
    let journal = pool(events, "failover", OBSERVER).await;
    (cp, journal)
}

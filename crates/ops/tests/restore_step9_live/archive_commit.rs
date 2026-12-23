//! Lose the last reply on either side of COMMIT. A retry in a fresh
//! operator knows the operation, fixed installations and store only.
use super::*;
use crate::{PgConnectOptions, PgPoolOptions, archive_run, variable};
use metrilark_ops::restore::cp_restore::RestoreReader;
use std::time::Duration;

pub(super) fn fault(slot: Slot) -> Option<usize> {
    let fault = fs::read_to_string("commit-drop").ok()?;
    match (slot, fault.as_str()) {
        (Slot::A, "before-a") | (Slot::B, "before-b") => Some(3),
        (Slot::A, "after-a") | (Slot::B, "after-b") => Some(4),
        (Slot::A, "finish-a") | (Slot::B, "finish-b") => Some(5),
        (Slot::B, "apply-before-b") => Some(6),
        (Slot::A, "apply-after-a") => Some(7),
        _ => None,
    }
}

pub(super) async fn barrier() {
    fs::write("guard-ready", b"").unwrap();
    tokio::time::timeout(Duration::from_secs(8), async {
        while !fs::exists("guard-release").unwrap() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap()
}

pub(in super::super) async fn held_cut(primary: &Node, step: impl Future<Output = bool>) {
    let standby = original_standby();
    let path = primary
        .state_dir
        .join("first-cuts")
        .join(id(76).to_string())
        .join("body.ndjson");
    let other = primary.state_dir.join("saved-body");
    fs::write("guard-block", b"").unwrap();
    let interrupt = async {
        while !fs::exists("guard-ready").unwrap() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(primary.store().lock().is_err());
        assert!(standby.store().lock().is_err());
        // A separate writer ignoring the advisory lock substitutes a
        // regular file of the right size after the initial measurement.
        fs::rename(&path, &other).unwrap();
        let mut bytes = fs::read(&other).unwrap();
        bytes[0] ^= 1;
        fs::write(&path, bytes).unwrap();
        fs::set_permissions(&path, fs::metadata(&other).unwrap().permissions()).unwrap();
        fs::write("guard-release", b"").unwrap();
    };
    let (ok, ()) = tokio::time::timeout(Duration::from_secs(12), async {
        tokio::join!(step, interrupt)
    })
    .await
    .unwrap();
    assert!(!ok);
    fs::rename(other, path).unwrap();
    for file in ["guard-ready", "guard-block", "guard-release"] {
        fs::remove_file(file).unwrap();
    }
    for node in [primary, &standby] {
        assert!(node.store().lock().is_ok())
    }
}

pub(super) async fn boundaries(
    db: &PgPool,
    node: &Node,
    kind: LiveStep,
    perform: impl AsyncFn() -> bool,
) {
    let (sql, after) = match kind {
        LiveStep::BindLedger => ("SELECT count(*) FROM ledger_rebase_operation", "after-b"),
        LiveStep::Source => (
            "SELECT count(*) FROM operator_event WHERE details->>'step'='7'",
            "after-a",
        ),
        LiveStep::Unchanged => (
            "SELECT count(*) FROM operator_event WHERE details->>'step'='8'",
            "finish-b",
        ),
        _ => unreachable!(),
    };
    assert_eq!(count(db, sql).await, 0);
    if kind == LiveStep::BindLedger {
        held_cut(node, perform()).await;
        assert_eq!(count(db, sql).await, 0);
    }
    for fault in ["before-a", "before-b", after] {
        fs::write("commit-drop", fault).unwrap();
        assert!(!perform().await, "{fault} was acknowledged");
        fs::remove_file("commit-drop").unwrap();
        assert_eq!(fs::read_to_string("commit-hit").unwrap(), fault);
        fs::remove_file("commit-hit").unwrap();
        assert_eq!(count(db, sql).await, i64::from(fault == after), "{fault}");
    }
    restart(db, kind).await;
    assert_eq!(count(db, sql).await, 1);
}

async fn restart(db: &PgPool, kind: LiveStep) {
    let mut child = Command::new(env::current_exe().unwrap());
    let database: String = sqlx::query_scalar("SELECT current_database()::text")
        .fetch_one(db)
        .await
        .unwrap();
    child
        .env_clear()
        .env("PATH", env::current_dir().unwrap())
        .env(MODE, "retry-choice")
        .env("RETRY_STEP", format!("{kind:?}"))
        .env("METRILARK__CONTROL_DB__DATABASE", database)
        .env(archive_run::PORT, env::var(archive_run::PORT).unwrap())
        .args(["--ignored", "--exact", TEST, "--nocapture"]);
    for key in ["PORT", "PASSWORD"] {
        child.env(
            format!("METRILARK__CONTROL_DB__{key}"),
            variable(key).unwrap(),
        );
    }
    live::forward(&mut child);
    assert!(child.status().unwrap().success());
    assert_eq!(
        fs::read_to_string("retry-complete").unwrap(),
        format!("{kind:?}")
    );
    fs::remove_file("retry-complete").unwrap();
}

pub(in super::super) async fn retry() {
    assert_eq!(env::var(live::CASE).unwrap(), "selected");
    let kind = match env::var("RETRY_STEP").unwrap().as_str() {
        "BindLedger" => LiveStep::BindLedger,
        "Source" => LiveStep::Source,
        "Unchanged" => LiveStep::Unchanged,
        _ => panic!("invalid retry"),
    };
    let database = variable("DATABASE").unwrap();
    assert!(database.starts_with("salt_rotator_billing_"));
    let connect = async |role: &str| {
        let opts = PgConnectOptions::new_without_pgpass()
            .host("127.0.0.1")
            .port(variable("PORT").unwrap().parse().unwrap())
            .database(&database)
            .username(role)
            .password(&variable("PASSWORD").unwrap());
        PgPoolOptions::new()
            .max_connections(2)
            .connect_with(opts)
            .await
            .unwrap()
    };
    let restore = connect("cp_restore").await;
    let seal = RestoreReader::new(restore.clone())
        .ledger_cursor()
        .await
        .unwrap()
        .unwrap()
        .sealed_until
        .unwrap();
    restore.close().await;
    let journal = archive_run::journal_pair().await;
    let pool = connect("cp_failover").await;
    let cp = Failover::new(pool.clone());
    let peers = nodes();
    let endpoint = Endpoint::Remote(&peers, Slot::A);
    let primary = original_node();
    let standby = original_standby();
    let op = id(76);
    let clients =
        crate::archive_bucket::Clients::new(env::var(archive_run::PORT).unwrap().parse().unwrap());
    let selected = Box::pin(cut_store::selection::reopen_pair(
        &primary,
        &standby,
        op,
        &clients.evidence,
        &clients.versions,
        &clients.archive,
    ))
    .await
    .unwrap();
    let plan = selected
        .load_plan(&clients.archive, seal)
        .await
        .unwrap()
        .unwrap();
    let cut = Box::pin(cp.reopen_live_cut(op, &journal, endpoint, &primary))
        .await
        .unwrap();
    let proof = cut_store::reopen(&primary, &cut.header, cut.manifest)
        .unwrap()
        .with_ledger(&selected)
        .unwrap();
    Box::pin(cp.confirm_live_step(kind, &cut.request, proof, &journal, endpoint, Some(&plan)))
        .await
        .unwrap();
    journal.close().await;
    pool.close().await;
    fs::write("retry-complete", format!("{kind:?}")).unwrap();
}

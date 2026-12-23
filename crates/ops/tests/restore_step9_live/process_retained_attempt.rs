//! Step 15 receives a verification start time, never an operator-supplied
//! operation, receipt, volume, pause or snapshot.
use super::*;
use std::process::Stdio;
use tokio::io::AsyncWriteExt;

type Database = (String, u16);

pub(in super::super) async fn child() {
    assert_eq!(rustix::process::geteuid().as_raw(), 22006);
    let (control, events, since): (Database, Database, DateTime<Utc>) =
        serde_json::from_reader(std::io::stdin().lock()).unwrap();
    let (cp, journal) = commit::observers(control, events).await;
    let nodes = metrilark_ops::host::recovery::registered_readers().unwrap();
    let attempt = cp.begin_verify(since).await.unwrap();
    let result =
        Box::pin(cp.check_retained_hours(&attempt, &journal, Endpoint::Remote(&nodes, Slot::A)))
            .await;
    assert!(cp.require_verified(since).await.is_err());
    writeln!(
        std::io::stdout().lock(),
        "\nstep15-digest={}",
        serde_json::to_string(&result.ok()).unwrap()
    )
    .unwrap();
}

async fn remote(
    db: &PgPool,
    journal: &PgPool,
    since: DateTime<Utc>,
    action: impl AsyncFnOnce(),
) -> Option<[u8; 32]> {
    let name = async |pool: &PgPool| -> Database {
        (
            sqlx::query_scalar("SELECT current_database()::text")
                .fetch_one(pool)
                .await
                .unwrap(),
            pool.connect_options().get_port(),
        )
    };
    let message = serde_json::to_vec(&(name(db).await, name(journal).await, since)).unwrap();
    let calls = || fs::metadata(reader::SESSION_CALLS).unwrap().len();
    let before = calls();
    let mut child = tokio::process::Command::new(env::current_exe().unwrap())
        .uid(22006)
        .gid(22006)
        .current_dir("/usr/local/bin/restore-operator")
        .env_clear()
        .env("PATH", "/usr/local/bin/restore-operator")
        .env("METRILARK__ENV", "test")
        .env(MODE, "retained-verify")
        .env(commit::AUDIT, env::var_os(commit::AUDIT).unwrap())
        .env(commit::OBSERVER, env::var_os(commit::OBSERVER).unwrap())
        .args(["--ignored", "--exact", TEST, "--nocapture"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&message)
        .await
        .unwrap();
    action().await;
    let result = child.wait_with_output().await.unwrap();
    assert!(result.status.success());
    assert_eq!(calls(), before + 1);
    let stdout = String::from_utf8(result.stdout).unwrap();
    let mut lines = stdout
        .lines()
        .filter_map(|s| s.strip_prefix("step15-digest="));
    let answer = serde_json::from_str(lines.next().unwrap()).unwrap();
    assert!(lines.next().is_none());
    answer
}

pub(super) async fn verify(
    db: &PgPool,
    cp: &Failover,
    journal: &PgPool,
    since: DateTime<Utc>,
    expected: [u8; 32],
    (id, receipt): &(Uuid, Value),
) {
    // Older receipts are readable for diagnostics only. A missing source
    // must not be reconstructed from current counters or caller values.
    let mut legacy = receipt.clone();
    legacy["result"]
        .as_object_mut()
        .unwrap()
        .remove("source")
        .unwrap();
    edit_receipt(db, *id, &legacy).await;
    let old = cp.begin_verify(since).await.unwrap();
    Box::pin(cp.retained_source_pin(&old, journal))
        .await
        .unwrap();
    assert!(
        Box::pin(cp.check_retained_hours(&old, journal, Endpoint::Local(Slot::A)))
            .await
            .is_err()
    );
    edit_receipt(db, *id, receipt).await;
    if !commit::installed() {
        return;
    }
    if let Some(link) = session::Link::open().await {
        fs::write("retained-drop", []).unwrap();
        assert!(
            Box::pin(remote(db, journal, since, async || {}))
                .await
                .is_none()
        );
        assert!(!fs::exists("retained-drop").unwrap());
        for case in ["superseded", "history", "receipt"] {
            fs::write("verify-gate", []).unwrap();
            let action = async || {
                tokio::time::timeout(std::time::Duration::from_secs(8), async {
                    while !fs::exists("verify-ready").unwrap() {
                        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
                    }
                })
                .await
                .unwrap();
                if case == "superseded" {
                    cp.begin_verify(since).await.unwrap();
                } else if case == "receipt" {
                    let mut changed = receipt.clone();
                    changed["result"]["source"]["certificate"] = json!(Uuid::new_v4());
                    edit_receipt(db, *id, &changed).await;
                } else {
                    sqlx::query("INSERT INTO journal.ledger_position_history SELECT dataset_id,activation_id,epoch,txid,201,at - interval '1 microsecond' FROM journal.ledger_position WHERE singleton")
                        .execute(journal).await.unwrap();
                }
                fs::remove_file("verify-ready").unwrap();
            };
            let answer = Box::pin(remote(db, journal, since, action)).await;
            if case == "receipt" {
                edit_receipt(db, *id, receipt).await;
            }
            if case == "history" {
                assert_eq!(
                    sqlx::query("DELETE FROM journal.ledger_position_history WHERE seq=201")
                        .execute(journal)
                        .await
                        .unwrap()
                        .rows_affected(),
                    1
                );
            }
            assert!(answer.is_none());
            assert!(cp.prepare_release(since).await.is_err());
        }
        assert_eq!(
            Box::pin(remote(db, journal, since, async || {})).await,
            Some(expected)
        );
        Box::pin(session::cli::exercise(link, db, cp, journal, since)).await;
        writeln!(std::io::stdout().lock(), "step15 remote reservation passed").unwrap();
    } else {
        let attempt = cp.begin_verify(since).await.unwrap();
        assert_eq!(
            Box::pin(cp.check_retained_hours(&attempt, journal, Endpoint::Local(Slot::A)))
                .await
                .unwrap(),
            expected
        );
    }
    assert!(cp.require_verified(since).await.is_err());
    assert!(cp.prepare_release(since).await.is_err());
}

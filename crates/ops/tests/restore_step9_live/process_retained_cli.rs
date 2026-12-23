//! Run the installed verification command on the isolated retained branch.
//! Neither a successful source read nor an interrupted read permits release.
use super::*;
use std::os::unix::fs::chown;

async fn history(db: &PgPool) -> Vec<Value> {
    sqlx::query_scalar("SELECT details->'result' FROM operator_event WHERE action='restore.run' AND details->>'step'='15' ORDER BY id")
        .fetch_all(db).await.unwrap()
}

pub(in super::super) async fn exercise(
    link: Link,
    db: &PgPool,
    cp: &Failover,
    journal: &PgPool,
    since: DateTime<Utc>,
) {
    assert!(enabled());
    let Link {
        _reader,
        ssh,
        server,
    } = link;
    let mut server = Some(server);
    let dir = Path::new(DIR);
    let registration = dir.join("nodes.json");
    let parked = dir.join("nodes.offline");
    let calls = || fs::metadata(reader::SESSION_CALLS).unwrap().len();
    let mut connections = Vec::new();
    for (pool, section, key) in [
        (db, "FAILOVER_DB", commit::AUDIT),
        (journal, "JOURNAL_FAILOVER_DB", commit::OBSERVER),
    ] {
        let database: String = sqlx::query_scalar("SELECT current_database()::text")
            .fetch_one(pool)
            .await
            .unwrap();
        let password = dir.join(section);
        fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o400)
            .open(&password)
            .unwrap()
            .write_all(env::var(key).unwrap().as_bytes())
            .unwrap();
        chown(&password, Some(UID), Some(UID)).unwrap();
        connections.push((
            section,
            database,
            pool.connect_options().get_port(),
            password,
        ));
    }
    for case in ["one", "missing", "offline", "online", "superseded", "retry"] {
        let before = history(db).await;
        let count = calls();
        let mut command = tokio::process::Command::new("/usr/local/bin/metrilark");
        command
            .uid(UID)
            .gid(UID)
            .current_dir(dir)
            .env_clear()
            .env("PATH", dir)
            .env("METRILARK__ENV", "test")
            .kill_on_drop(true)
            .args(["restore", "verify", "--started-at", &since.to_rfc3339()])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (section, database, port, file) in &connections {
            let prefix = format!("METRILARK__{section}__");
            command
                .env(format!("{prefix}DATABASE"), database)
                .env(format!("{prefix}PORT"), port.to_string())
                .env(format!("{prefix}PASSWORD_FILE"), file);
        }
        let expected = match case {
            "one" => {
                command.env("METRILARK__JOURNAL_FAILOVER_DB__MAX_CONNECTIONS", "1");
                "journal_failover_configuration_invalid"
            }
            "missing" => {
                fs::rename(&registration, &parked).unwrap();
                "ledger_readers_unavailable"
            }
            "offline" => {
                stop_loopback(server.take().unwrap()).await;
                "ledger_replay_unconfirmed"
            }
            "superseded" => {
                fs::write("verify-gate", []).unwrap();
                "ledger_replay_unconfirmed"
            }
            _ => "ledger_hourly_evidence_unavailable",
        };
        let child = command.spawn().unwrap();
        if case == "superseded" {
            tokio::time::timeout(std::time::Duration::from_secs(8), async {
                while !fs::exists("verify-ready").unwrap() {
                    tokio::time::sleep(std::time::Duration::from_millis(15)).await;
                }
            })
            .await
            .unwrap();
            cp.begin_verify(since).await.unwrap();
            fs::remove_file("verify-ready").unwrap();
        }
        let output = child.wait_with_output().await.unwrap();
        if case == "missing" {
            fs::rename(&parked, &registration).unwrap();
        }
        if case == "offline" {
            server = Some(ssh.start().await);
        }
        let out = String::from_utf8_lossy(&output.stdout);
        let err = String::from_utf8_lossy(&output.stderr);
        for key in [commit::AUDIT, commit::OBSERVER] {
            let value = env::var(key).unwrap();
            assert!(!out.contains(&value) && !err.contains(&value));
        }
        let codes: Vec<_> = err
            .lines()
            .filter(|s| {
                !s.is_empty()
                    && s.len() < 90
                    && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
            })
            .collect();
        let stale = case == "superseded";
        assert!(!output.status.success());
        assert_eq!(
            codes,
            [if stale {
                "restore_verify_record_failed"
            } else {
                "restore_incomplete"
            }],
            "{case}"
        );
        let dispatched = matches!(case, "online" | "superseded" | "retry");
        assert_eq!(calls(), count + u64::from(dispatched), "{case}");
        let mut reports = out
            .lines()
            .filter_map(|s| serde_json::from_str::<Value>(s).ok())
            .filter(|row| row["checks"].is_array());
        let report = reports.next().unwrap();
        assert!(reports.next().is_none());
        assert_eq!(report["verified"], false);
        assert!(report.get("ledger_binding").is_none());
        let checks = report["checks"].as_array().unwrap();
        assert_eq!(checks.len(), 10);
        assert_eq!(
            checks[6],
            json!({"check":"ledger","outcome":"unavailable","code":expected}),
            "{case}"
        );
        let rows = history(db).await;
        assert_eq!(&rows[..before.len()], before);
        let [first, last] = &rows[before.len()..] else {
            panic!("unexpected verify history")
        };
        assert_eq!(first["pending"], true);
        if stale {
            assert_eq!(last["pending"], true);
            assert_ne!(first["attempt"], last["attempt"]);
        } else {
            assert_eq!(first["attempt"], report["attempt"]);
            assert_eq!(*last, report);
        }
        assert!(cp.require_verified(since).await.is_err());
        assert!(cp.prepare_release(since).await.is_err());
    }
    stop_loopback(server.take().unwrap()).await;
    writeln!(std::io::stdout().lock(), "installed retained verify passed").unwrap();
}

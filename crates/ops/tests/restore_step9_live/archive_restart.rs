//! After the original operator exits, launch a separate reader each time.
//! Only the supervisor can alter the disposable database and test files.
use super::*;
use crate::{Database, PgConnectOptions, PgPoolOptions, archive_bucket::Clients, archive_run};
use std::{os::unix::fs::PermissionsExt, path::Path};

const DB: &str = "METRILARK_TEST_RECHECK_DB";
const LOGIN: &str = "METRILARK_TEST_RECHECK_LOGIN";
const RESULT: &str = "out/recheck-result.json";

pub(super) async fn recheck() {
    for name in [
        "METRILARK__CONTROL_DB__PASSWORD",
        live::PASSWORD,
        "METRILARK_TEST_ANALYTICS_KEY",
        "METRILARK_TEST_ISOLATED_ARCHIVE",
        "METRILARK_TEST_STEP9_DAY",
        "METRILARK_TEST_STEP9_CASE",
    ] {
        assert!(env::var_os(name).is_none());
    }
    let database = env::var(DB).unwrap();
    assert!(database.starts_with("salt_rotator_billing_"));
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(
            PgConnectOptions::new_without_pgpass()
                .host("127.0.0.1")
                .port(5432)
                .database(&database)
                .username("cp_failover")
                .password(&env::var(LOGIN).unwrap()),
        )
        .await
        .unwrap();
    let role: String = sqlx::query_scalar("SELECT session_user::text")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(role, "cp_failover");
    let clients = Clients::new(env::var(archive_run::PORT).unwrap().parse().unwrap());
    let op = id(76);
    assert_eq!(rustix::process::geteuid().as_raw(), reader::UID);
    let private = std::path::PathBuf::from(env::var_os("METRILARK_TEST_PRIVATE").unwrap());
    for name in ["store-initial", "store-standby"] {
        assert!(!Path::new(name).exists());
        assert_eq!(
            fs::read_dir(private.join(name)).unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
    }
    let cp = Failover::new(pool.clone());
    let peers = nodes();
    let result = Box::pin(cp.recheck_registered_hours(
        op,
        &peers,
        &clients.evidence,
        &clients.versions,
        &clients.archive,
    ))
    .await;
    pool.close().await;
    fs::write(RESULT, serde_json::to_vec(&result.ok()).unwrap()).unwrap();
}

pub(super) async fn supervise(root: &Path, mut operator: Command, port: u16) {
    assert_eq!(root, env::current_dir().unwrap());
    assert_eq!(env::var(live::CASE).unwrap(), "selected");
    assert_eq!(std::env::consts::OS, "linux");
    let replacement = Database::new().await;
    let admin = &replacement.admin;
    let name: String = sqlx::query_scalar("SELECT current_database()::text")
        .fetch_one(admin)
        .await
        .unwrap();
    assert!(name.starts_with("salt_rotator_billing_"));
    operator.env("METRILARK__CONTROL_DB__DATABASE", &name);
    assert!(operator.status().unwrap().success());
    assert_eq!(fs::read("verified").unwrap(), b"ok");

    // Give the new process a distinct login secret for the test role only.
    let password = Uuid::new_v4().simple().to_string();
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "ALTER ROLE cp_failover PASSWORD '{password}'"
    )))
    .execute(admin)
    .await
    .unwrap();
    let reader = reader::Reader::new(root);
    let dir = &reader.home.0;
    let report = dir.join(RESULT);
    let launch = async || {
        assert!(!report.exists());
        let child = tokio::process::Command::new(env::current_exe().unwrap())
            .current_dir(dir)
            .uid(reader::UID)
            .gid(reader::UID)
            .env_clear()
            .env("PATH", dir)
            .env("METRILARK_TEST_PRIVATE", root)
            .env(MODE, "recheck")
            .env(DB, &name)
            .env(LOGIN, &password)
            .env(archive_run::PORT, port.to_string())
            .args(["--ignored", "--exact", TEST, "--nocapture"])
            .kill_on_drop(true)
            .output()
            .await
            .unwrap();
        assert!(
            child.status.success(),
            "recheck failed: {}",
            String::from_utf8_lossy(&child.stderr)
        );
        let reply: Value = serde_json::from_slice(&fs::read(&report).unwrap()).unwrap();
        fs::remove_file(&report).unwrap();
        reply
    };
    let events = async || {
        sqlx::query_as::<_, (Uuid, Value)>(
            "SELECT id,details FROM operator_event WHERE action='restore.run' ORDER BY id",
        )
        .fetch_all(admin)
        .await
        .unwrap()
    };
    let before = events().await;
    let expected = json!({"archive_days":14,"sealed_rows":3,"analytics_checked":1});
    let installed = origin::preflight::Installed::audit(&name, &password, port);
    // A disconnected server or a changed pin must fail before dispatch.
    // Once both pins are restored we expect exactly the comparison and
    // a separate readback of the same completed pair.
    fs::File::create_new(reader::SESSION_CALLS).unwrap();
    let server = Box::pin(installed.audit_loopback(
        id(76),
        async |op| installed.hours(op, None).await,
        &events,
    ))
    .await;
    assert!(fs::read(reader::SESSION_CALLS).unwrap().is_empty());
    Box::pin(installed.hours(id(76), Some(&expected))).await;
    assert_eq!(fs::read(reader::SESSION_CALLS).unwrap(), b"xx");
    Box::pin(installed.hours(id(977), None)).await;
    assert_eq!(fs::read(reader::SESSION_CALLS).unwrap(), b"xx");
    fs::remove_file(reader::SESSION_CALLS).unwrap();
    assert_eq!(events().await, before);
    assert_eq!(Box::pin(launch()).await, expected);

    let body = origin::original_node()
        .state_dir
        .join("first-cuts")
        .join(id(76).to_string())
        .join("body.ndjson");
    let original = body.with_extension("prior");
    fs::rename(&body, &original).unwrap();
    let mut bytes = fs::read(&original).unwrap();
    bytes[0] ^= 1;
    fs::write(&body, bytes).unwrap();
    fs::set_permissions(&body, fs::metadata(&original).unwrap().permissions()).unwrap();
    assert_eq!(Box::pin(launch()).await, Value::Null);
    Box::pin(installed.hours(id(76), None)).await;
    fs::rename(&original, &body).unwrap();
    assert_eq!(events().await, before);

    for (slot, installation, node) in [
        ("slot_a", id(1), origin::original_node()),
        ("slot_b", id(2), origin::original_standby()),
    ] {
        let known = dir
            .join("known_hosts")
            .join(format!("{slot}-{installation}"));
        let saved = known.with_extension("offline");
        fs::rename(&known, &saved).unwrap();
        assert_eq!(Box::pin(launch()).await, Value::Null);
        fs::rename(saved, known).unwrap();

        let path = node.state_dir.join("ledger-registration/manifest.json");
        let original = path.with_extension("saved");
        fs::rename(&path, &original).unwrap();
        fs::write(&path, serde_json::to_vec(&Uuid::new_v4()).unwrap()).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
        assert_eq!(Box::pin(launch()).await, Value::Null);
        fs::rename(original, path).unwrap();
    }
    let (key, selected) = before
        .iter()
        .find(|(_, d)| d["step"] == "9.archive")
        .unwrap();
    let replace = async |key: &Uuid, value: &Value| {
        let changed = sqlx::query("UPDATE operator_event SET details=$1 WHERE id=$2")
            .bind(value)
            .bind(key)
            .execute(admin)
            .await
            .unwrap();
        assert_eq!(changed.rows_affected(), 1);
    };
    for field in ["missing", "receipt", "bytes"] {
        let mut bad = selected.clone();
        let value = &mut bad["result"];
        match field {
            "missing" => {
                value.as_object_mut().unwrap().remove("readback").unwrap();
            }
            "receipt" => value["readback"]["receipt"] = json!(vec![99u8; 32]),
            _ => {
                value["readback"]["bytes"] = json!(value["readback"]["bytes"].as_u64().unwrap() + 1)
            }
        }
        replace(key, &bad).await;
        assert_eq!(Box::pin(launch()).await, Value::Null);
        replace(key, selected).await;
    }
    // A restart cannot create a missing reservation or complete a partial
    // pair. Neither case may even reach the worker session.
    let hours: Vec<_> = before
        .iter()
        .filter(|(_, d)| d["step"] == "9.hours")
        .collect();
    assert_eq!(hours.len(), 2);
    for (event, details) in hours {
        let mut hidden = details.clone();
        hidden["step"] = json!("fixture-hidden");
        replace(event, &hidden).await;
        fs::write("worker-interrupt", "version").unwrap();
        assert_eq!(Box::pin(launch()).await, Value::Null);
        Box::pin(installed.hours(id(76), None)).await;
        assert!(fs::exists("worker-interrupt").unwrap());
        fs::remove_file("worker-interrupt").unwrap();
        replace(event, details).await;
        assert_eq!(events().await, before);
    }
    assert_eq!(Box::pin(launch()).await, expected);
    fs::write("compare-interrupt", "version").unwrap();
    Box::pin(installed.hours(id(76), None)).await;
    assert_eq!(fs::read_to_string("compare-hit").unwrap(), "version");
    fs::remove_file("compare-hit").unwrap();
    assert_eq!(events().await, before);
    Box::pin(installed.hours(id(76), Some(&expected))).await;
    if let Some(server) = server {
        origin::preflight::stop_loopback(server).await;
        fs::File::create_new(reader::SESSION_CALLS).unwrap();
        Box::pin(installed.hours(id(76), None)).await;
        assert!(fs::read(reader::SESSION_CALLS).unwrap().is_empty());
        fs::remove_file(reader::SESSION_CALLS).unwrap();
        assert_eq!(events().await, before);
        writeln!(std::io::stdout().lock(), "loopback OpenSSH Recheck passed").unwrap();
    }
    drop(installed);
    assert_eq!(events().await, before);
    writeln!(std::io::stdout().lock(), "installed hourly recheck passed").unwrap();
    // The reply must still refer to the same completion event, even when
    // an otherwise identical replacement appears during the remote read.
    let old = before
        .iter()
        .find(|(_, d)| d["step"] == "9.hours" && d["result"].get("checkpoint").is_some())
        .unwrap()
        .0;
    // Interrupt both the first independent read and the later worker pass.
    for trigger in ["compare-interrupt", "worker-interrupt"] {
        fs::write(trigger, "rebind").unwrap();
        let swap = async {
            while !fs::exists("compare-hit").unwrap() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            let fresh: Uuid = sqlx::query_scalar(
                "UPDATE operator_event SET id=uuidv7() WHERE id=$1 RETURNING id",
            )
            .bind(old)
            .fetch_one(admin)
            .await
            .unwrap();
            fs::write("rebind-done", b"").unwrap();
            fresh
        };
        let (reply, fresh) = tokio::time::timeout(std::time::Duration::from_secs(25), async {
            tokio::join!(Box::pin(launch()), Box::pin(swap))
        })
        .await
        .unwrap();
        assert_eq!(reply, Value::Null);
        sqlx::query("UPDATE operator_event SET id=$1 WHERE id=$2")
            .bind(old)
            .bind(fresh)
            .execute(admin)
            .await
            .unwrap();
        for file in ["compare-hit", "rebind-done"] {
            fs::remove_file(file).unwrap();
        }
        assert_eq!(Box::pin(launch()).await, expected);
    }
    for fault in ["version", "disconnect"] {
        fs::write("compare-interrupt", fault).unwrap();
        assert_eq!(Box::pin(launch()).await, Value::Null);
        assert_eq!(fs::read_to_string("compare-hit").unwrap(), fault);
        fs::remove_file("compare-hit").unwrap();
        if fault == "disconnect" {
            fs::rename("missing-standby", "store-standby").unwrap();
        }
    }
    for fault in ["before-a", "after-b"] {
        fs::write("worker-interrupt", fault).unwrap();
        assert_eq!(Box::pin(launch()).await, Value::Null);
        for name in ["compare-hit", "commit-hit", "commit-drop"] {
            assert_eq!(fs::read_to_string(name).unwrap(), fault);
            fs::remove_file(name).unwrap();
        }
    }
    assert_eq!(Box::pin(launch()).await, expected);
    assert_eq!(events().await, before);
    Box::pin(transition::exercise(admin, &name, &password, port)).await;
    fs::write("host-checked.ready", b"").unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(12), async {
        while !fs::exists("host-checked.done").unwrap() {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    writeln!(std::io::stdout().lock(), "fresh operator checks passed").unwrap();
}

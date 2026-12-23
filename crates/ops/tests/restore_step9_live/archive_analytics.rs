//! Replay the installed operator commands against the replacement database
//! and the disposable analytics server. The child has no supervisor login.
use super::*;
use crate::{execute, fixture_day};
use chrono::{DateTime, NaiveDate, Utc};
use rustix::process::{Gid, Uid};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::time::Duration;
use tokio::{process::Command as Operator, time::timeout};

#[path = "archive_checkpoint.rs"]
pub(super) mod checkpoint;
#[path = "archive_copies.rs"]
mod copies;

const UID: u32 = 22006;
const CH: &str = "/run/secrets/restore-analytics";
const CP: &str = "/run/secrets/restore-projects";
const AUDIT: &str = "/run/secrets/restore-audit";
const FROM: &str = "2026-12-11T00:00:00Z";
const TO: &str = "2026-12-11T03:00:00Z";
const REASON: &str = "journal_new_epoch";

fn ordered_path() -> bool {
    env::var("METRILARK_TEST_RESTORE_PATH").as_deref() == Ok("ordered")
}

fn database() -> &'static str {
    if ordered_path() {
        "metrilark"
    } else {
        "normal"
    }
}

fn install(path: &str, password: &str) {
    fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o400)
        .open(path)
        .unwrap()
        .write_all(password.as_bytes())
        .unwrap();
    rustix::fs::chown(path, Some(Uid::from_raw(UID)), Some(Gid::from_raw(UID))).unwrap();
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Attempt {
    LostAudit,
    Denied,
    Retry,
}

async fn command(name: &str, step: &str, attempt: Attempt) {
    let mut child = Operator::new("/usr/local/bin/metrilark");
    child
        .uid(UID)
        .gid(UID)
        .current_dir("/")
        .kill_on_drop(true)
        .env_clear()
        .args(["restore", "run", "--step", step])
        .env("METRILARK__CLICKHOUSE__URL", "http://127.0.0.1:8123")
        .env(
            "METRILARK__CLICKHOUSE__DATABASE",
            if attempt == Attempt::Denied {
                "drift"
            } else {
                database()
            },
        )
        .env("METRILARK__CLICKHOUSE__USER", "floor_check")
        .env("METRILARK__CLICKHOUSE__PASSWORD_FILE", CH);
    for (section, path) in [("FAILOVER_DB", AUDIT), ("RESTORE_DB", CP)] {
        let prefix = format!("METRILARK__{section}__");
        child
            .env(format!("{prefix}DATABASE"), name)
            .env(format!("{prefix}PASSWORD_FILE"), path);
    }
    if step == "14" {
        child.args(["--from", FROM, "--to", TO, "--reason", REASON]);
    }
    let output = timeout(Duration::from_secs(12), child.output())
        .await
        .unwrap()
        .unwrap();
    let out = String::from_utf8_lossy(&output.stdout);
    let err = String::from_utf8_lossy(&output.stderr);
    for path in [CH, CP, AUDIT] {
        let value = fs::read_to_string(path).unwrap();
        assert!(!out.contains(&value) && !err.contains(&value));
    }
    let expected = match attempt {
        Attempt::LostAudit => "restore_step_record_failed",
        Attempt::Denied => "ch_restore_clickhouse",
        Attempt::Retry if step == "13" => {
            "restore step 13: projects=2 updated=3 staging_floor=unknown"
        }
        Attempt::Retry => {
            "restore step 14: reason=journal_new_epoch inserted=0 existing=3 unknown_environment=1"
        }
    };
    assert_eq!(
        output.status.success(),
        attempt == Attempt::Retry,
        "step {step} expected {expected}"
    );
    // Structured diagnostics on stdout can include "ch restore step failed".
    let summaries: Vec<_> = out
        .lines()
        .filter(|line| line.starts_with("restore step "))
        .collect();
    if output.status.success() {
        assert_eq!(summaries, [expected]);
    } else {
        assert!(summaries.is_empty());
        assert!(
            err.lines().any(|line| line == expected),
            "step {step} expected {expected}"
        );
    }
}

async fn verify_floors(admin: &PgPool) {
    let day = fixture_day();
    let projects: Vec<(Uuid, NaiveDate, NaiveDate)> =
        sqlx::query_as("SELECT id,raw_floor_date,agg_floor_date FROM project ORDER BY id")
            .fetch_all(admin)
            .await
            .unwrap();
    assert_eq!(
        projects,
        vec![
            (
                id(8),
                if ordered_path() {
                    day.pred_opt().unwrap()
                } else {
                    day
                },
                day.pred_opt().unwrap()
            ),
            (id(18), day, day - chrono::Duration::days(7))
        ]
    );
}

async fn gaps(admin: &PgPool) -> Vec<Uuid> {
    type RecordedGap = (Uuid, Uuid, Uuid, DateTime<Utc>, DateTime<Utc>, String);
    let rows: Vec<RecordedGap> = sqlx::query_as(
        "SELECT id,project_id,environment_id,from_ts,to_ts,reason FROM data_gaps ORDER BY environment_id"
    ).fetch_all(admin).await.unwrap();
    assert_eq!(rows.len(), 3);
    let mut ids = vec![];
    for ((key, project, env, from, to, reason), (p, e)) in
        rows.into_iter().zip([(8, 9), (18, 19), (8, 56)])
    {
        assert_eq!((project, env), (id(p), id(e)));
        assert_eq!(from, FROM.parse::<DateTime<Utc>>().unwrap());
        assert_eq!(to, TO.parse::<DateTime<Utc>>().unwrap());
        assert_eq!(reason, REASON);
        ids.push(key);
    }
    ids
}

async fn history(admin: &PgPool, step: &str) -> Vec<Value> {
    crate::pg_rows::restore_step_results(admin, step).await
}

pub(super) async fn prepare(admin: &PgPool, name: &str, password: &str) {
    assert!(name.starts_with("salt_rotator_billing_"));
    assert_eq!(env::var("METRILARK_TEST_ANALYTICS_PORT").unwrap(), "8123");
    let file = fs::symlink_metadata(CH).unwrap();
    assert!(file.is_file() && file.len() == 48 && file.nlink() == 1);
    assert_eq!(
        (file.uid(), file.gid(), file.mode() & 0o7777),
        (UID, UID, 0o400)
    );
    let restore = Uuid::new_v4().simple().to_string();
    assert!(restore != password);
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "ALTER ROLE cp_restore PASSWORD '{restore}'"
    )))
    .execute(admin)
    .await
    .unwrap();
    install(CP, &restore);
    install(AUDIT, password);
}

pub(super) fn cleanup() {
    for path in [CH, CP, AUDIT] {
        fs::remove_file(path).unwrap();
    }
}

pub(super) async fn exercise(admin: &PgPool, cp: &Failover, since: DateTime<Utc>, name: &str) {
    let day = fixture_day();
    crate::pg_rows::set_floor_dates(admin, day - chrono::Duration::days(7)).await;
    // Only the restored database has this environment. Conversely, 55
    // exists only in ClickHouse and cannot be inserted into data_gaps.
    crate::pg_rows::insert_staging_environment(admin, id(56), id(8)).await;
    assert_eq!(
        crate::count(admin, "SELECT count(*) FROM data_gaps").await,
        0
    );

    let mut keys = None;
    for step in ["13", "14"] {
        assert!(history(admin, step).await.is_empty());
        // The work commits on other connections. Reject only the final
        // audit insert, so the first process exits with a durable pending row.
        execute(admin,"ALTER TABLE operator_event ADD CONSTRAINT fixture_lost_audit CHECK (NOT (action='restore.run' AND details->>'step' IN ('13','14') AND details#>>'{result,complete}'='true')) NOT VALID").await;
        command(name, step, Attempt::LostAudit).await;
        execute(
            admin,
            "ALTER TABLE operator_event DROP CONSTRAINT fixture_lost_audit",
        )
        .await;
        let pending = history(admin, step).await;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0]["pending"], true);
        verify_floors(admin).await;
        if step == "14" {
            keys = Some(gaps(admin).await);
        }
        assert!(cp.begin_verify(since).await.is_err());
        assert!(cp.require_verified(since).await.is_err());
        command(name, step, Attempt::Denied).await;
        let failed = history(admin, step).await;
        assert_eq!(failed.len(), 3);
        assert_eq!(failed[2]["code"], "ch_restore_clickhouse");
        assert_eq!(failed[1]["attempt"], failed[2]["attempt"]);
        assert!(cp.begin_verify(since).await.is_err());
        assert!(cp.require_verified(since).await.is_err());
        command(name, step, Attempt::Retry).await;
        let rows = history(admin, step).await;
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0], pending[0]);
        assert_eq!(rows[3]["attempt"], rows[4]["attempt"]);
        assert_ne!(rows[3]["attempt"], rows[1]["attempt"]);
        assert_ne!(rows[3]["attempt"], rows[0]["attempt"]);
        assert_eq!(rows[4]["complete"], true);
        let done = &rows[4]["done"];
        if step == "13" {
            assert_eq!(
                done,
                &json!({"projects":2,"updated":3,"staging_floor":"unknown"})
            );
        } else {
            assert_eq!(done["existing"], 3);
            assert_eq!(done["inserted"], 0);
            assert_eq!(done["unknown_environment"], 1);
            assert_eq!(Some(gaps(admin).await), keys);
        }
        verify_floors(admin).await;
        assert!(cp.require_verified(since).await.is_err());
    }
    writeln!(std::io::stdout().lock(), "restore steps 13 and 14 passed").unwrap();
}

#[path = "archive_verification.rs"]
mod verification;

pub(super) use verification::verify;

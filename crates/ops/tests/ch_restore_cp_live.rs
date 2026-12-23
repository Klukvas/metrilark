//! 4-07 S21: the control-plane writes of `ch restore` steps 13–14 under the
//! real `cp_restore` login on a live migrated control plane
//! (`scripts/ci.sh --only integration`).
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

#[path = "../../storage/tests/billing_schema_live/fixture.rs"]
mod fixture;

use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use fixture::Database;
use metrilark_ops::restore::cp_restore::ch_steps::{
    Break, GapReason, GapRow, GapsWritten, ProjectFloors, environments, write_floors, write_gaps,
};
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use uuid::Uuid;

fn variable(key: &str) -> Option<String> {
    std::env::var(format!("METRILARK__CONTROL_DB__{key}")).ok()
}

/// The fixture's roles are its own: the role gets the superuser's password
/// for the test and logs in for real, so `session_user` is the role.
async fn login(db: &PgPool, role: &str) -> PgPool {
    let password = variable("PASSWORD").expect("METRILARK__CONTROL_DB__PASSWORD");
    fixture::set_login_password(role).await;
    let database: String = sqlx::query_scalar("SELECT current_database()::text")
        .fetch_one(db)
        .await
        .expect("database");
    let options = PgConnectOptions::new()
        .host(&variable("HOST").unwrap_or_else(|| "127.0.0.1".to_owned()))
        .port(variable("PORT").map_or(5432, |port| port.parse().expect("port")))
        .username(role)
        .password(&password)
        .database(&database);
    PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap_or_else(|error| panic!("{role} pool: {error}"))
}

/// A project with one environment; returns both ids.
async fn seed(db: &PgPool) -> (Uuid, Uuid) {
    // The owner check is deferred: organization and owner in one transaction.
    let mut tx = db.begin().await.expect("seed tx");
    let user: Uuid = sqlx::query_scalar(
        "INSERT INTO public.user (email,email_canonical,name) VALUES ($1,$1,'Restore') RETURNING id",
    )
    .bind(format!("restore-{}@example.test", Uuid::new_v4().simple()))
    .fetch_one(&mut *tx)
    .await
    .expect("user");
    let organization: Uuid = sqlx::query_scalar(
        "INSERT INTO public.organization (name,created_by,trial_eligible) VALUES ('Restore',$1,true) RETURNING id",
    )
    .bind(user)
    .fetch_one(&mut *tx)
    .await
    .expect("organization");
    sqlx::query(
        "INSERT INTO public.membership (organization_id,user_id,role) VALUES ($1,$2,'owner')",
    )
    .bind(organization)
    .bind(user)
    .execute(&mut *tx)
    .await
    .expect("owner");
    let project: Uuid = sqlx::query_scalar(
        "INSERT INTO public.project (organization_id,name,timezone) VALUES ($1,'Site','UTC') RETURNING id",
    )
    .bind(organization)
    .fetch_one(&mut *tx)
    .await
    .expect("project");
    let environment: Uuid = sqlx::query_scalar(
        "INSERT INTO public.environment (project_id,kind,hostname_filter_enabled) VALUES ($1,'production',true) RETURNING id",
    )
    .bind(project)
    .fetch_one(&mut *tx)
    .await
    .expect("environment");
    tx.commit().await.expect("seed commit");
    (project, environment)
}

fn at(hour: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 1, hour, 0, 0)
        .single()
        .expect("time")
}

fn day(n: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 11, n).expect("date")
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL (METRILARK__CONTROL_DB__*)"]
async fn restore_step14_writes_data_gap_per_break() {
    let database = Database::new().await;
    let (project, environment) = seed(&database.admin).await;
    let restore = login(&database.admin, "cp_restore").await;
    let breaks = [
        Break {
            from: at(1),
            to: at(5),
            reason: GapReason::BackupOlderThanReplay,
        },
        Break {
            from: at(7),
            to: at(8),
            reason: GapReason::JournalNewEpoch,
        },
    ];
    // An environment only the analytics store knows (control plane older) is
    // counted, not written: the foreign key holds.
    let rows: Vec<GapRow> = breaks
        .into_iter()
        .flat_map(|gap| {
            [environment, Uuid::new_v4()].map(|environment_id| GapRow {
                project_id: project,
                environment_id,
                gap,
            })
        })
        .collect();
    let first = write_gaps(&restore, &rows).await.expect("gaps");
    assert_eq!(
        first,
        GapsWritten {
            inserted: 2,
            existing: 0,
            unknown_environment: 2
        }
    );
    let stored: Vec<(DateTime<Utc>, DateTime<Utc>, String)> = sqlx::query_as(
        "SELECT from_ts,to_ts,reason FROM public.data_gaps WHERE project_id=$1 AND environment_id=$2 ORDER BY from_ts",
    )
    .bind(project)
    .bind(environment)
    .fetch_all(&database.admin)
    .await
    .expect("stored gaps");
    assert_eq!(
        stored,
        vec![
            (at(1), at(5), "restore_backup_older_than_replay".to_owned()),
            (at(7), at(8), "journal_new_epoch".to_owned()),
        ]
    );
    let rerun = write_gaps(&restore, &rows).await.expect("rerun");
    assert_eq!((rerun.inserted, rerun.existing), (0, 2), "idempotent");
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL (METRILARK__CONTROL_DB__*)"]
async fn restore_step13_floors_written_under_cp_restore() {
    let database = Database::new().await;
    let (project, _) = seed(&database.admin).await;
    sqlx::query("UPDATE public.project SET raw_floor_date=$2,agg_floor_date=$2 WHERE id=$1")
        .bind(project)
        .bind(day(20))
        .execute(&database.admin)
        .await
        .expect("restored control plane floors");
    let restore = login(&database.admin, "cp_restore").await;
    let floors = [ProjectFloors {
        project_id: project,
        raw_floor_date: Some(day(3)),
        agg_floor_date: None,
    }];
    assert_eq!(write_floors(&restore, &floors).await.expect("floors"), 1);
    let stored: (Option<NaiveDate>, Option<NaiveDate>) =
        sqlx::query_as("SELECT raw_floor_date,agg_floor_date FROM public.project WHERE id=$1")
            .bind(project)
            .fetch_one(&database.admin)
            .await
            .expect("floors");
    assert_eq!(
        stored,
        (Some(day(3)), Some(day(20))),
        "lowered to CH; no agg rows keep"
    );
}

/// 4-07 S21b: every environment of the control plane, across more than one
/// page, ids only (`cp_behavior` keeps the other columns refused).
#[tokio::test]
#[ignore = "needs compose PostgreSQL (METRILARK__CONTROL_DB__*)"]
async fn restore_reads_every_environment_id_under_cp_restore() {
    let database = Database::new().await;
    let (project, environment) = seed(&database.admin).await;
    sqlx::query(
        "WITH p AS (INSERT INTO public.project (organization_id,name,timezone) \
         SELECT organization_id,'Site '||g,'UTC' FROM public.project, generate_series(1,1100) g WHERE id=$1 RETURNING id) \
         INSERT INTO public.environment (project_id,kind,hostname_filter_enabled) SELECT id,'production',true FROM p",
    )
    .bind(project)
    .execute(&database.admin)
    .await
    .expect("more environments than one page");
    let expected: i64 = sqlx::query_scalar("SELECT count(*) FROM public.environment")
        .fetch_one(&database.admin)
        .await
        .expect("count");
    let restore = login(&database.admin, "cp_restore").await;
    let read = environments(&restore).await.expect("environments");
    assert_eq!(i64::try_from(read.len()).expect("len"), expected);
    assert!(read.contains(&(project, environment)));
    let mut ids: Vec<Uuid> = read.iter().map(|pair| pair.1).collect();
    ids.dedup();
    assert_eq!(ids.len(), read.len(), "each environment once, in id order");
}

#[tokio::test]
#[ignore = "requires an isolated migrated control plane"]
async fn restore_step14_lost_reply_preserves_the_original_gap() {
    use metrilark_ops::restore::cp_failover::Failover;
    use serde_json::json;
    let database = Database::new().await;
    let (project_id, environment_id) = seed(&database.admin).await;
    let restore = login(&database.admin, "cp_restore").await;
    let cp = Failover::new(login(&database.admin, "cp_failover").await);
    let since = Utc::now() - chrono::Duration::minutes(1);
    cp.pause_for_restore("gap retry").await.unwrap();
    let gap = Break::parse(
        "2026-12-01T04:00:00.001234+02:00",
        "2026-12-01T03:00:00Z",
        "journal_new_epoch",
    )
    .unwrap();
    let row = GapRow {
        project_id,
        environment_id,
        gap,
    };
    let mut invalid = row;
    invalid.gap.from += chrono::Duration::nanoseconds(1);
    assert!(write_gaps(&restore, &[row, invalid]).await.is_err());
    let mut target = json!({"from":gap.from,"to":gap.to,"reason":gap.reason.as_str()});
    let lost = cp.begin_mutation("14", target.clone()).await.unwrap();
    let first = write_gaps(&restore, &[row, row]).await.unwrap();
    assert_eq!((first.inserted, first.existing), (1, 1));
    drop(lost);
    assert!(cp.begin_verify(since).await.is_err());
    let retry = cp.begin_mutation("14", target.clone()).await.unwrap();
    let again = write_gaps(&restore, &[row]).await.unwrap();
    assert_eq!((again.inserted, again.existing), (0, 1));
    target["inserted"] = json!(again.inserted);
    target["existing"] = json!(again.existing);
    target["unknown_environment"] = json!(again.unknown_environment);
    retry
        .finish(json!({"complete":true,"done":target}))
        .await
        .unwrap();
    cp.begin_verify(since).await.unwrap();
    let rows: Vec<(DateTime<Utc>, DateTime<Utc>, String)> =
        sqlx::query_as("SELECT from_ts,to_ts,reason FROM public.data_gaps WHERE environment_id=$1")
            .bind(environment_id)
            .fetch_all(&database.admin)
            .await
            .unwrap();
    assert_eq!(rows, [(gap.from, gap.to, gap.reason.as_str().to_owned())]);
    cp.close().await;
}

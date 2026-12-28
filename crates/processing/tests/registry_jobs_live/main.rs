//! Live property-key registry under real `cp_collector` LOGIN (3-02 S6 fix).
//!
//! Covers: upsert does not rewrite `deleted`; live-limit admission under
//! project-row locks with two parallel writers (99 live → one allowed, one
//! auto_denied); a window pass zeroes `events_7d` of event names unseen in
//! the window (3-02 fix); a pass reads keys and names from ClickHouse rows
//! (4-13 B1 fix). Uses the same migrated control-plane template as
//! retention.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod cp_pg;
mod unknown_project;

use chrono::{NaiveDate, TimeZone, Utc};
use clickhouse::Client;
use cp_pg::{
    World, day, insert_key, insert_name, key_row, live_count, name_row, observed, observed_name,
    seed_project, try_collector_upsert_against_deleted,
};
use metrilark_core::config::{EnvSource, Settings};
use metrilark_processing::{LIVE_KEY_LIMIT, RegistryJobs, admit_new_key};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use tokio::sync::Barrier;
use uuid::Uuid;

async fn collector_jobs(world: &World) -> RegistryJobs {
    RegistryJobs::new(world.collector_pool().await, Client::default())
}

#[tokio::test]
#[ignore = "requires live PostgreSQL (scripts/ci.sh --only integration)"]
async fn e6_live_upsert_does_not_rewrite_deleted() {
    let world = World::new().await;
    let project = seed_project(&world.admin).await;
    insert_key(&world.admin, project, "email", "deleted").await;
    // Extra deleted rows must not count toward the live limit either.
    for i in 0..5 {
        insert_key(&world.admin, project, &format!("gone{i}"), "deleted").await;
    }
    let (status_before, events_before, probable_before) =
        key_row(&world.admin, project, "email").await;
    assert_eq!(status_before, "deleted");

    let jobs = collector_jobs(&world).await;
    let counts = jobs
        .apply_observed(&[observed(project, "email")], &[])
        .await
        .expect("apply");
    assert_eq!(counts.property_keys_upserted, 0);

    // Direct upsert under cp_collector — ON CONFLICT must not touch deleted.
    let pool = world.collector_pool().await;
    assert_eq!(
        try_collector_upsert_against_deleted(&pool, project).await,
        0
    );

    let (status_after, events_after, probable_after) =
        key_row(&world.admin, project, "email").await;
    assert_eq!(status_after, "deleted");
    assert_eq!(events_after, events_before);
    assert_eq!(probable_after, probable_before);
    assert_eq!(live_count(&world.admin, project).await, 0);
}

#[tokio::test]
#[ignore = "requires live PostgreSQL (scripts/ci.sh --only integration)"]
async fn e6_live_parallel_admission_at_99_live() {
    assert_eq!(LIVE_KEY_LIMIT, 100);
    let world = World::new().await;
    let project = seed_project(&world.admin).await;
    for i in 0..99 {
        insert_key(&world.admin, project, &format!("live{i}"), "allowed").await;
    }
    for i in 0..11 {
        insert_key(&world.admin, project, &format!("deleted{i}"), "deleted").await;
    }
    assert_eq!(live_count(&world.admin, project).await, 99);
    assert!(matches!(
        admit_new_key(99),
        metrilark_processing::KeyAdmission::Allowed
    ));
    assert!(matches!(
        admit_new_key(100),
        metrilark_processing::KeyAdmission::AutoDenied
    ));

    let jobs_a = Arc::new(collector_jobs(&world).await);
    let jobs_b = Arc::new(collector_jobs(&world).await);
    let barrier = Arc::new(Barrier::new(2));
    let key_a = "race_a".to_owned();
    let key_b = "race_b".to_owned();

    let barrier_a = barrier.clone();
    let jobs_a_task = jobs_a.clone();
    let handle_a = tokio::spawn(async move {
        barrier_a.wait().await;
        jobs_a_task
            .apply_observed(&[observed(project, &key_a)], &[])
            .await
            .expect("pass a")
    });
    let barrier_b = barrier.clone();
    let jobs_b_task = jobs_b.clone();
    let handle_b = tokio::spawn(async move {
        barrier_b.wait().await;
        jobs_b_task
            .apply_observed(&[observed(project, &key_b)], &[])
            .await
            .expect("pass b")
    });

    let (a, b) = tokio::join!(handle_a, handle_b);
    let a = a.expect("join a");
    let b = b.expect("join b");
    assert_eq!(a.property_keys_upserted + b.property_keys_upserted, 2);
    assert_eq!(
        a.auto_denied + b.auto_denied,
        1,
        "exactly one of two parallel admissions must auto_deny"
    );

    let (status_a, _, _) = key_row(&world.admin, project, "race_a").await;
    let (status_b, _, _) = key_row(&world.admin, project, "race_b").await;
    let statuses = BTreeSet::from([status_a.as_str(), status_b.as_str()]);
    assert_eq!(
        statuses,
        BTreeSet::from(["allowed", "auto_denied"]),
        "statuses={status_a},{status_b}"
    );
    // Both allowed and auto_denied count as live (deleted excluded only).
    assert_eq!(live_count(&world.admin, project).await, 101);
}

#[tokio::test]
#[ignore = "requires live PostgreSQL (scripts/ci.sh --only integration)"]
async fn e6_live_window_pass_zeroes_event_names_unseen_in_the_window() {
    let world = World::new().await;
    let project = seed_project(&world.admin).await;
    let window_start = day() - chrono::Duration::days(6);
    let before_window = window_start - chrono::Duration::days(1);
    insert_name(&world.admin, project, "stale", 40, before_window).await;
    insert_name(&world.admin, project, "edge", 5, window_start).await;
    insert_name(&world.admin, project, "fresh", 9, before_window).await;

    let jobs = collector_jobs(&world).await;
    // A partial observation set never zeroes anything.
    let counts = jobs
        .apply_observed(&[], &[observed_name(project, "fresh", 3)])
        .await
        .expect("apply observed");
    assert_eq!(counts.event_names_zeroed, 0);
    assert_eq!(name_row(&world.admin, project, "stale").await.0, 40);

    let counts = jobs
        .apply_window(window_start, &[], &[observed_name(project, "fresh", 3)])
        .await
        .expect("apply window");
    assert_eq!(counts.event_names_upserted, 1);
    assert_eq!(counts.event_names_zeroed, 1, "only the stale name drops");
    assert_eq!(
        name_row(&world.admin, project, "stale").await,
        (0, before_window),
        "counter reset, last_seen_on kept"
    );
    assert_eq!(
        name_row(&world.admin, project, "edge").await,
        (5, window_start),
        "first day of the window is inside it"
    );
    assert_eq!(name_row(&world.admin, project, "fresh").await, (3, day()));

    // Idempotent: a second pass finds nothing left to zero.
    let counts = jobs
        .apply_window(window_start, &[], &[observed_name(project, "fresh", 3)])
        .await
        .expect("apply window again");
    assert_eq!(counts.event_names_zeroed, 0);
}

/// One event of `project` on `day` with one string property, as the worker writes it.
const INSERT_EVENT: &str = r#"
INSERT INTO events_raw (project_id, environment_id, analytic_date, name, properties)
SELECT {project:UUID}, {environment:UUID}, {day:Date}, {name:String}, map({key:String}, {value:String})
"#;

/// An engagement signal (ADR-0011): its name is no event name of the project.
const INSERT_SIGNAL: &str = r#"
INSERT INTO events_raw (project_id, environment_id, analytic_date, name, pageview_id, engaged_ms)
SELECT {project:UUID}, {environment:UUID}, {day:Date}, 'engagement', 'pageview-of-the-signal', 1500
"#;

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("missing {name}"))
}

/// The worker's ClickHouse login, which the registry pass reads with.
fn worker_client() -> Client {
    let password = std::env::var("METRILARK_DEV_CLICKHOUSE_WORKER_PASSWORD")
        .or_else(|_| std::env::var("METRILARK__CLICKHOUSE__PASSWORD"))
        .expect("worker or migration ClickHouse password");
    Client::default()
        .with_url(env("METRILARK__CLICKHOUSE__URL"))
        .with_user("worker")
        .with_password(password)
        .with_database(
            std::env::var("METRILARK__CLICKHOUSE__DATABASE").unwrap_or_else(|_| "metrilark".into()),
        )
}

async fn ensure_clickhouse_schema() {
    let settings = Settings::load_from(EnvSource::Map(HashMap::from_iter(std::env::vars())))
        .expect("settings");
    metrilark_storage::clickhouse_migrations::migrate_clickhouse(&settings.clickhouse)
        .await
        .expect("migrate-clickhouse");
}

/// Every earlier test fed the pass prepared rows: the ClickHouse answer itself
/// never had a row, so a decoding failure of the UUID and Date columns stayed
/// hidden until the stand's pass met real events. The pass reads every
/// project of its seven-day window, so the rows sit in a window of their own
/// (March 2033): `builder_live` writes 2031-03-04 for a project the control
/// plane does not have, which broke the key registry's foreign key here. The
/// CI services are created fresh for each run, so the rows are not removed.
#[tokio::test]
#[ignore = "requires live PostgreSQL and ClickHouse (scripts/ci.sh --only integration)"]
async fn e6_live_pass_learns_keys_and_names_from_clickhouse_rows() {
    ensure_clickhouse_schema().await;
    let world = World::new().await;
    let project = seed_project(&world.admin).await;
    let ch = worker_client();
    let first = NaiveDate::from_ymd_opt(2033, 3, 8).unwrap();
    let last = NaiveDate::from_ymd_opt(2033, 3, 9).unwrap();
    for (day, value) in [(first, "a"), (last, "b"), (last, "c")] {
        ch.query(INSERT_EVENT)
            .param("project", project)
            .param("environment", Uuid::new_v4())
            .param("day", day)
            .param("name", "signup")
            .param("key", "plan")
            .param("value", value)
            .execute()
            .await
            .expect("insert a raw event");
    }
    ch.query(INSERT_SIGNAL)
        .param("project", project)
        .param("environment", Uuid::new_v4())
        .param("day", last)
        .execute()
        .await
        .expect("insert a signal");

    let jobs = RegistryJobs::new(world.collector_pool().await, ch);
    let now = Utc.with_ymd_and_hms(2033, 3, 10, 12, 0, 0).unwrap();
    let counts = jobs
        .run_at(now)
        .await
        .expect("registry pass over ClickHouse rows");
    assert!(!counts.paused);
    assert_eq!(counts.property_keys_upserted, 1);
    assert_eq!(counts.event_names_upserted, 1);
    assert_eq!(
        key_row(&world.admin, project, "plan").await,
        ("allowed".to_owned(), 3, false)
    );
    assert_eq!(name_row(&world.admin, project, "signup").await, (3, last));
}

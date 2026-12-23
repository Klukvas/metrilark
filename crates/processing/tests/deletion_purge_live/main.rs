//! 4-06 S19: `exports_purge` and `control_plane_purge` on a live migrated
//! control plane under `cp_deletion_runner` (`scripts/ci.sh --only
//! integration`); the export bucket is in memory.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod backend_keys;
#[path = "../../../storage/tests/billing_schema_live/fixture.rs"]
mod fixture;
mod invitation_scope;
mod invitations;
mod key_evidence;
#[allow(dead_code)]
#[path = "../../../storage/tests/billing_schema_live/lifecycle.rs"]
mod lifecycle;
mod rows;
#[allow(dead_code)]
#[path = "../../../storage/tests/lifecycle_fence_live/seed.rs"]
mod seed;
#[allow(dead_code)]
#[path = "../deletion_runner_live/support.rs"]
mod support;

use chrono::{DateTime, Utc};
use fixture::Database;
use lifecycle::{Org, organization, request, schedule};
use metrilark_processing::deletion::purge::{ControlPlanePurge, ExportsPurge};
use metrilark_processing::deletion::steps::{Step, StepOutcome};
use metrilark_storage::deletion_runner::jobs::{OpenJob, open_jobs};
use metrilark_storage::export_store::ExportPrefix;
use rows::{Bucket, ORGANIZATION_TABLES, PROJECT_TABLES, count, exports};
use seed::{due_now, fence, project};
use sqlx::PgPool;
use std::sync::Arc;
use support::{Journal, Memory, runner, runner_pool, tick};
use uuid::Uuid;

async fn project_job(db: &PgPool) -> (Org, Uuid, Uuid) {
    let org = organization(db).await;
    let site = project(db, org, "Purged site").await;
    let job = schedule(db, ("project", site), Some(org.owner))
        .await
        .expect("schedule");
    due_now(db, job).await;
    (org, site, job)
}

async fn open_job(runner: &PgPool, id: Uuid) -> OpenJob {
    open_jobs(runner)
        .await
        .expect("open jobs")
        .into_iter()
        .find(|job| job.id == id)
        .expect("open job")
}

/// The runner calls the purge steps only in `deleting.purging`; the owner
/// functions they use refuse any other state.
async fn purging(db: &PgPool, job: Uuid) {
    sqlx::query("UPDATE public.deletion_job SET state='deleting.purging' WHERE id=$1")
        .bind(job)
        .execute(db)
        .await
        .expect("purging");
}

async fn database_now(db: &PgPool) -> DateTime<Utc> {
    sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(db)
        .await
        .expect("now")
}

type ExportRow = (
    String,
    bool,
    Option<String>,
    Option<DateTime<Utc>>,
    Option<DateTime<Utc>>,
);

async fn export_row(db: &PgPool, id: Uuid) -> ExportRow {
    sqlx::query_as(
        "SELECT state,enc_identity IS NULL,error_code,expires_at,finished_at FROM public.export WHERE id=$1",
    )
    .bind(id)
    .fetch_one(db)
    .await
    .expect("export row")
}

async fn keyed_exports(db: &PgPool, project: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM public.export WHERE project_id=$1 AND enc_identity IS NOT NULL",
    )
    .bind(project)
    .fetch_one(db)
    .await
    .expect("keyed exports")
}

async fn hold(db: &PgPool, org: Uuid, project: Uuid) {
    sqlx::query(
        "INSERT INTO public.registry_hold (registry_seq,kind,organization_id,project_id) \
         VALUES (nextval('public.deletion_registry_seq'),'project',$1,$2)",
    )
    .bind(org)
    .bind(project)
    .execute(db)
    .await
    .expect("hold");
}

fn object(prefix: &ExportPrefix, export: Uuid) -> String {
    format!("{}{export}.csv.age", prefix.as_str())
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn exports_purge_expires_now_and_stamps_failures() {
    let database = Database::new().await;
    let db = &database.admin;
    let (org, site, job) = project_job(db).await;
    let [ready, queued, running] = exports(db, org.id, site, org.owner).await;
    let other_site = project(db, org, "Kept site").await;
    let [kept, _, _] = exports(db, org.id, other_site, org.owner).await;
    let pool = runner_pool(db).await;
    let step = ExportsPurge::new(pool.clone(), Arc::new(Bucket::default()));
    let job = open_job(&pool, job).await;

    let before = database_now(db).await;
    assert_eq!(step.run(&job).await, Ok(StepOutcome::Done));
    let after = database_now(db).await;
    let within = |at: Option<DateTime<Utc>>| at.is_some_and(|at| before <= at && at <= after);

    let (state, keyless, code, expires_at, finished_at) = export_row(db, ready).await;
    assert_eq!((state.as_str(), keyless, code), ("expired", true, None));
    assert!(
        within(expires_at),
        "the early expiry is now: {expires_at:?}"
    );
    assert_eq!(finished_at, None);
    for failed in [queued, running] {
        let (state, keyless, code, _, finished_at) = export_row(db, failed).await;
        assert_eq!(
            (state.as_str(), keyless, code.as_deref()),
            ("failed", true, Some("entity_deleted"))
        );
        assert!(within(finished_at), "the failure moment: {finished_at:?}");
    }
    let (state, keyless, ..) = export_row(db, kept).await;
    assert_eq!((state.as_str(), keyless), ("ready", false));

    // A repeat finds nothing to end: the moments stay.
    assert_eq!(step.run(&job).await, Ok(StepOutcome::Done));
    assert_eq!(export_row(db, ready).await.3, expires_at);
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn exports_purge_shreds_keys_before_objects() {
    let database = Database::new().await;
    let db = &database.admin;
    let (org, site, job) = project_job(db).await;
    let [ready, _, running] = exports(db, org.id, site, org.owner).await;
    let other_site = project(db, org, "Kept site").await;
    let prefix = ExportPrefix::project(org.id, site);
    let other = ExportPrefix::project(org.id, other_site);
    let bucket = Arc::new(Bucket::default());
    bucket.insert(object(&prefix, ready));
    bucket.insert(object(&other, Uuid::new_v4()));
    // The running export's PUT lands after the step's delete.
    bucket.upload_late(object(&prefix, running));
    let pool = runner_pool(db).await;
    let step = ExportsPurge::new(pool.clone(), bucket.clone());
    let job = open_job(&pool, job).await;

    assert_eq!(step.run(&job).await, Ok(StepOutcome::Pending));
    assert_eq!(bucket.under(&prefix), vec![object(&prefix, running)]);
    assert_eq!(
        keyed_exports(db, site).await,
        0,
        "the late object is unreadable"
    );

    assert_eq!(step.run(&job).await, Ok(StepOutcome::Done));
    assert!(bucket.under(&prefix).is_empty());
    assert_eq!(bucket.under(&other).len(), 1);
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn control_plane_purge_clears_adr0007_p12_list() {
    let database = Database::new().await;
    let db = &database.admin;
    let org = organization(db).await;
    let site = project(db, org, "Purged site").await;
    rows::project_rows(db, org.id, site, org.owner).await;
    rows::organization_rows(db, org.id, site, org.owner).await;
    let kept_org = organization(db).await;
    let kept_site = project(db, kept_org, "Kept site").await;
    rows::project_rows(db, kept_org.id, kept_site, kept_org.owner).await;
    let job = request(db, org).await;
    due_now(db, job).await;
    fence(db, job).await.expect("fence");
    purging(db, job).await;
    let pool = runner_pool(db).await;
    let step = ControlPlanePurge::new(pool.clone());
    let job = open_job(&pool, job).await;

    assert_eq!(step.run(&job).await, Ok(StepOutcome::Done));
    assert_eq!(step.run(&job).await, Ok(StepOutcome::Done), "idempotent");

    for table in PROJECT_TABLES {
        assert_eq!(count(db, table, "project_id", site).await, 0, "{table}");
        assert!(
            count(db, table, "project_id", kept_site).await > 0,
            "{table} of another org"
        );
    }
    for table in ORGANIZATION_TABLES {
        assert_eq!(
            count(db, table, "organization_id", org.id).await,
            0,
            "{table}"
        );
    }
    let names: (Option<String>, Option<String>, Option<Uuid>) =
        sqlx::query_as("SELECT name,timezone,primary_goal_id FROM public.project WHERE id=$1")
            .bind(site)
            .fetch_one(db)
            .await
            .expect("project tombstone");
    assert_eq!(names, (None, None, None));
    let organization_name: Option<String> =
        sqlx::query_scalar("SELECT name FROM public.organization WHERE id=$1")
            .bind(org.id)
            .fetch_one(db)
            .await
            .expect("organization tombstone");
    assert_eq!(organization_name, None);

    // Key rows stay revoked with their hash; only the free fields go.
    let (backend, public) = seed::keys(db, site).await;
    assert_eq!(
        backend,
        vec![(Some("organization_deletion".to_owned()), true)]
    );
    assert_eq!(public, vec![Some("organization_deletion".to_owned())]);
    let named: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.backend_key k JOIN public.environment e ON e.id=k.environment_id \
         WHERE e.project_id=$1 AND (k.name IS NOT NULL OR k.created_by IS NOT NULL)",
    )
    .bind(site)
    .fetch_one(db)
    .await
    .expect("named keys");
    assert_eq!(named, 0);
    let paused: (i64, i64) = sqlx::query_as(
        "SELECT count(*),count(*) FILTER (WHERE ingest_paused_at IS NOT NULL OR ingest_pause_reason IS NOT NULL OR paused_by IS NOT NULL) \
         FROM public.environment WHERE project_id=$1",
    )
    .bind(site)
    .fetch_one(db)
    .await
    .expect("environments");
    assert_eq!(paused, (1, 0), "the environment stays, unpaused");
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn held_records_skipped_by_runner_and_exports_purge() {
    let database = Database::new().await;
    let db = &database.admin;
    let (org, site, job_id) = project_job(db).await;
    let [ready, ..] = exports(db, org.id, site, org.owner).await;
    rows::project_rows(db, org.id, site, org.owner).await;
    let prefix = ExportPrefix::project(org.id, site);
    let bucket = Arc::new(Bucket::default());
    bucket.insert(object(&prefix, ready));
    hold(db, org.id, site).await;
    let pool = runner_pool(db).await;
    let exports_step = ExportsPurge::new(pool.clone(), bucket.clone());
    let control_plane = ControlPlanePurge::new(pool.clone());
    let job = open_job(&pool, job_id).await;

    assert_eq!(exports_step.run(&job).await, Ok(StepOutcome::Pending));
    assert_eq!(control_plane.run(&job).await, Ok(StepOutcome::Pending));
    assert_eq!(keyed_exports(db, site).await, 3, "no key shredded");
    assert_eq!(bucket.under(&prefix).len(), 1, "no object deleted");
    assert_eq!(count(db, "goal", "project_id", site).await, 1);

    let steps: Vec<Box<dyn Step>> = vec![
        Box::new(ExportsPurge::new(pool.clone(), bucket.clone())),
        Box::new(ControlPlanePurge::new(pool.clone())),
    ];
    let runner = runner(db, Arc::new(Memory::default()), steps).await;
    let mut journal = Journal {
        leads: true,
        cursor: 0,
    };
    assert_eq!(tick(&runner, &mut journal).await.held, vec![job_id]);

    sqlx::query("UPDATE public.registry_hold SET voided_at=now() WHERE project_id=$1")
        .bind(site)
        .execute(db)
        .await
        .expect("void");
    assert_eq!(exports_step.run(&job).await, Ok(StepOutcome::Done));
    assert_eq!(keyed_exports(db, site).await, 0);
}

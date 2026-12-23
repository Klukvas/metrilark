//! Control-plane reads of the end-to-end tests, as the admin of the owned
//! database: what the runner left behind and what the owners were sent.
use chrono::{DateTime, Utc};
use metrilark_storage::lifecycle_copy::{CopyEvent, LifecycleCopy};
use sqlx::PgPool;
use uuid::Uuid;

pub const DELETED: &str = "deleted";
pub const CANCELLED: &str = "cancelled";

/// The only environment the seed gives a project.
pub async fn environment(db: &PgPool, project: Uuid) -> Uuid {
    sqlx::query_scalar("SELECT id FROM public.environment WHERE project_id=$1")
        .bind(project)
        .fetch_one(db)
        .await
        .expect("environment")
}

/// The newest registry number; the journal cursor is moved up to it.
pub async fn registry_head(db: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT COALESCE(max(registry_seq),0) FROM public.deletion_registry")
        .fetch_one(db)
        .await
        .expect("registry head")
}

/// `(user_id, kind, created_at)` of the job's letters, oldest first.
pub async fn letters(db: &PgPool, job: Uuid) -> Vec<(Option<Uuid>, String, DateTime<Utc>)> {
    sqlx::query_as(
        "SELECT user_id,kind,created_at FROM public.notification_outbox \
         WHERE deletion_job_id=$1 ORDER BY created_at,id",
    )
    .bind(job)
    .fetch_all(db)
    .await
    .expect("letters")
}

/// `(requested_at, purge_after, completed_at)`: the dates the letters quote.
pub async fn dates(
    db: &PgPool,
    job: Uuid,
) -> (DateTime<Utc>, DateTime<Utc>, Option<DateTime<Utc>>) {
    sqlx::query_as(
        "SELECT requested_at,purge_after,completed_at FROM public.deletion_job WHERE id=$1",
    )
    .bind(job)
    .fetch_one(db)
    .await
    .expect("job dates")
}

/// The proof `deleting.verifying` stored.
pub async fn verification(db: &PgPool, job: Uuid) -> Option<serde_json::Value> {
    sqlx::query_scalar("SELECT verification FROM public.deletion_job WHERE id=$1")
        .bind(job)
        .fetch_one(db)
        .await
        .expect("verification")
}

/// `(lifecycle_seq, job, event, at)` of every lifecycle event of the jobs.
pub async fn lifecycle_events(
    db: &PgPool,
    jobs: &[Uuid],
) -> Vec<(i64, Uuid, String, DateTime<Utc>)> {
    sqlx::query_as(
        "SELECT lifecycle_seq,deletion_job_id,event,at FROM public.lifecycle_event \
         WHERE deletion_job_id=ANY($1) ORDER BY lifecycle_seq",
    )
    .bind(jobs)
    .fetch_all(db)
    .await
    .expect("lifecycle events")
}

/// The public identifiers of the project: the value the snippet carries.
pub async fn snippet_values(db: &PgPool, project: Uuid) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT i.value FROM public.public_identifier i \
         JOIN public.environment e ON e.id=i.environment_id WHERE e.project_id=$1 ORDER BY i.id",
    )
    .bind(project)
    .fetch_all(db)
    .await
    .expect("public identifiers")
}

/// Whether each backend key and each public identifier of the project is
/// suspended, as the request leaves them until a cancel.
pub async fn suspended(db: &PgPool, project: Uuid) -> Vec<bool> {
    sqlx::query_scalar(
        "SELECT k.suspended_at IS NOT NULL FROM public.backend_key k \
         JOIN public.environment e ON e.id=k.environment_id WHERE e.project_id=$1 \
         UNION ALL SELECT i.suspended_at IS NOT NULL FROM public.public_identifier i \
         JOIN public.environment e ON e.id=i.environment_id WHERE e.project_id=$1",
    )
    .bind(project)
    .fetch_all(db)
    .await
    .expect("suspensions")
}

/// The owner's cancel in the order `PgProjects::cancel_project_deletion`
/// keeps: `lifecycle_cancel` as `cp_api`, the `cancelled` event put into the
/// copy, then COMMIT. That event never enters the outbox (ADR-0007 п. 11), so
/// a cancel through SQL alone would leave it out of the copy.
pub async fn cancel_with_copy(db: &PgPool, owner: Uuid, job: Uuid, copy: &dyn LifecycleCopy) {
    let mut tx = crate::lifecycle::session_as(db, "cp_api").await;
    let seq: i64 = sqlx::query_scalar("SELECT public.lifecycle_cancel($1,$2)")
        .bind(job)
        .bind(owner)
        .fetch_one(&mut *tx)
        .await
        .expect("owner cancels deletion");
    let (target_kind, target_id, event, at) = sqlx::query_as(
        "SELECT target_kind,target_id,event,at FROM public.lifecycle_event WHERE lifecycle_seq=$1",
    )
    .bind(seq)
    .fetch_one(&mut *tx)
    .await
    .expect("cancelled event");
    let event = CopyEvent {
        lifecycle_seq: seq,
        deletion_job_id: Some(job),
        target_kind,
        target_id,
        event,
        at,
    };
    copy.put(&event.key(), event.body())
        .await
        .expect("cancelled event in the copy");
    tx.commit().await.expect("commit cancel");
}

/// `project_id` of the registry entry the job's fence wrote.
pub async fn registry_project(db: &PgPool, job: Uuid) -> Option<Uuid> {
    sqlx::query_scalar("SELECT project_id FROM public.deletion_registry WHERE id=$1")
        .bind(job)
        .fetch_one(db)
        .await
        .expect("registry entry of the job")
}

/// `(state, attempts, last_error, fence acked)`: why a job is still open.
pub async fn progress(db: &PgPool, job: Uuid) -> (String, i32, Option<String>, bool) {
    sqlx::query_as(
        "SELECT state,attempts,last_error,fence_acked_at IS NOT NULL \
         FROM public.deletion_job WHERE id=$1",
    )
    .bind(job)
    .fetch_one(db)
    .await
    .expect("job progress")
}

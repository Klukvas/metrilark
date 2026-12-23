//! Two connections on one deletion job: whoever takes the job row first wins
//! and the other one sees the result (ADR-0007 p. 5, 11).

use crate::lifecycle::{Org, failure, session_as};
use crate::seed::{
    CANCEL_FROM_COPY, FENCE, INVALID_STATE, RUNNER, Refusal, due_now, fence, project, refused,
    registry, state,
};
use sqlx::{PgPool, Postgres, Transaction};
use std::time::Duration;
use uuid::Uuid;

const WAIT_LIMIT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(50);

/// Until a backend running `call` waits for a lock held by another one.
async fn waits_for_lock(db: &PgPool, call: &str) {
    let started = std::time::Instant::now();
    loop {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE datname=current_database() \
             AND wait_event_type='Lock' AND query LIKE '%' || $1 || '%')",
        )
        .bind(call)
        .fetch_one(db)
        .await
        .expect("pg_stat_activity");
        if waiting {
            return;
        }
        assert!(
            started.elapsed() < WAIT_LIMIT,
            "{call} never waited for the lock"
        );
        tokio::time::sleep(POLL).await;
    }
}

/// The fence of a second connection while `holder` keeps its transaction open.
async fn fence_behind(
    db: &PgPool,
    holder: Transaction<'static, Postgres>,
    job: Uuid,
) -> Result<i64, Refusal> {
    let racing = tokio::spawn({
        let db = db.clone();
        async move { fence(&db, job).await }
    });
    waits_for_lock(db, "lifecycle_fence").await;
    holder.commit().await.expect("first transaction commits");
    racing.await.expect("racing fence")
}

/// Two fences of one job: one registry entry, the loser sees the fence.
pub async fn fences_race(db: &PgPool, job: Uuid) -> Result<i64, Refusal> {
    let mut first = session_as(db, RUNNER).await;
    sqlx::query_scalar::<_, i64>(FENCE)
        .bind(job)
        .fetch_one(&mut *first)
        .await
        .expect("first fence");
    fence_behind(db, first, job).await
}

pub async fn cancel_and_fence(db: &PgPool, org: Org) {
    // The API cancel holds the row inside the window; the window closes while
    // it waits for the PUT; the fence queues behind it and finds `cancelled`.
    let site = project(db, org, "Racing cancel").await;
    let job = crate::lifecycle::schedule(db, ("project", site), Some(org.owner))
        .await
        .expect("schedule");
    sqlx::query(
        "UPDATE public.deletion_job SET purge_after=now() + interval '2 seconds' WHERE id=$1",
    )
    .bind(job)
    .execute(db)
    .await
    .expect("window closes soon");
    let mut cancel = session_as(db, "cp_api").await;
    sqlx::query("SELECT public.lifecycle_cancel($1,$2)")
        .bind(job)
        .bind(org.owner)
        .execute(&mut *cancel)
        .await
        .expect("cancel inside the window");
    tokio::time::sleep(Duration::from_millis(2_200)).await;
    assert_eq!(fence_behind(db, cancel, job).await, refused(INVALID_STATE));
    assert_eq!(state(db, job).await, "cancelled");

    // The fence holds the row; the copy's cancel waits and finds `fenced`.
    let site = project(db, org, "Racing copy").await;
    let job = crate::lifecycle::schedule(db, ("project", site), Some(org.owner))
        .await
        .expect("schedule");
    let seq: i64 = sqlx::query_scalar("SELECT nextval('public.lifecycle_seq')")
        .fetch_one(db)
        .await
        .expect("burned number");
    due_now(db, job).await;
    let mut fencing = session_as(db, RUNNER).await;
    sqlx::query_scalar::<_, i64>(FENCE)
        .bind(job)
        .fetch_one(&mut *fencing)
        .await
        .expect("fence");
    let racing = tokio::spawn({
        let db = db.clone();
        async move {
            let mut tx = session_as(&db, RUNNER).await;
            sqlx::query(CANCEL_FROM_COPY)
                .bind(job)
                .bind(seq)
                .bind("2026-12-01T10:00:00Z")
                .execute(&mut *tx)
                .await
                .map(|_| ())
                .map_err(failure)
        }
    });
    waits_for_lock(db, "lifecycle_cancel_from_copy").await;
    fencing.commit().await.expect("fence commits");
    assert_eq!(racing.await.expect("racing cancel"), refused(INVALID_STATE));
    assert_eq!(state(db, job).await, "deleting.fenced");
    let fenced = registry(db, org).await;
    assert_eq!(fenced.iter().filter(|(_, id)| *id == job).count(), 1);
}

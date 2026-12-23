//! 4-04 S4: `lifecycle_subscription_resumed` (ADR-0007 p. 6 G4) — the only
//! way the subscription flag of a deletion job goes back to false.

use crate::fixture::Database;
use crate::lifecycle::{
    FOREIGN_ROLES, INSUFFICIENT_PRIVILEGE, Org, Subscription, cancel, failure, flag, organization,
    request, resumed, session_as, subscribe,
};
use sqlx::{PgPool, Postgres, Transaction};
use std::time::Duration;
use uuid::Uuid;

/// An organization in `deleting.scheduled` whose deletion cancelled renewal.
async fn flagged(db: &PgPool) -> (Org, Uuid) {
    let org = organization(db).await;
    subscribe(db, org, Subscription::Active).await;
    let job = request(db, org).await;
    assert!(flag(db, job).await, "fixture: the deletion set the flag");
    (org, job)
}

/// Waits until the session tagged `name` blocks on a lock.
async fn wait_blocked(db: &PgPool, name: &str) {
    for _ in 0..200 {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE application_name=$1 AND wait_event_type='Lock')",
        )
        .bind(name)
        .fetch_one(db)
        .await
        .expect("pg_stat_activity");
        if waiting {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("{name} never waited for the lifecycle lock");
}

/// Starts `resumed` in its own cp_api transaction and returns once it is
/// blocked behind `holder`; the task yields the result after commit.
async fn resumed_behind(db: &PgPool, org: Org, job: Uuid) -> tokio::task::JoinHandle<bool> {
    let name = format!("s4_resumed_{}", job.simple());
    let pool = db.clone();
    let tag = name.clone();
    let task = tokio::spawn(async move {
        let mut tx = session_as(&pool, "cp_api").await;
        sqlx::query("SELECT set_config('application_name',$1,true)")
            .bind(tag)
            .execute(&mut *tx)
            .await
            .expect("tag");
        let reset: bool = sqlx::query_scalar("SELECT public.lifecycle_subscription_resumed($1,$2)")
            .bind(org.id)
            .bind(job)
            .fetch_one(&mut *tx)
            .await
            .expect("resumed after the lock");
        tx.commit().await.expect("commit resumed");
        reset
    });
    wait_blocked(db, &name).await;
    task
}

async fn cancel_open(db: &PgPool, org: Org, job: Uuid) -> Transaction<'static, Postgres> {
    let mut tx = session_as(db, "cp_api").await;
    sqlx::query("SELECT public.lifecycle_cancel($1,$2)")
        .bind(job)
        .bind(org.owner)
        .execute(&mut *tx)
        .await
        .expect("cancel");
    tx
}

async fn job_state(db: &PgPool, job: Uuid) -> String {
    sqlx::query_scalar("SELECT state FROM public.deletion_job WHERE id=$1")
        .bind(job)
        .fetch_one(db)
        .await
        .expect("job state")
}

async fn repeat_and_wrong_targets(db: &PgPool) {
    let (org, job) = flagged(db).await;
    let (other, other_job) = flagged(db).await;
    assert!(
        !resumed(db, org.id, other_job).await,
        "another organization's job"
    );
    assert!(
        !resumed(db, other.id, job).await,
        "a job given under another org"
    );
    assert!(!resumed(db, org.id, Uuid::new_v4()).await, "unknown job");
    assert!(flag(db, other_job).await && flag(db, job).await);
    assert!(resumed(db, org.id, job).await, "the owner resumed renewal");
    assert!(!flag(db, job).await);
    assert!(!resumed(db, org.id, job).await, "a repeat is a no-op");
    assert!(flag(db, other_job).await, "only the given job changes");
}

async fn stale_and_terminal(db: &PgPool) {
    // A resumed of the previous cycle does not touch the current one.
    let (org, first) = flagged(db).await;
    cancel(db, org, first).await;
    let second = request(db, org).await;
    assert!(flag(db, second).await);
    assert!(!resumed(db, org.id, first).await, "stale cycle");
    assert!(flag(db, first).await && flag(db, second).await);

    // Fenced: past the cancel window the flag is history.
    let (org, job) = flagged(db).await;
    sqlx::query("UPDATE public.organization SET lifecycle_state='deleting.fenced',fenced_at=now() WHERE id=$1")
        .bind(org.id)
        .execute(db)
        .await
        .expect("org fenced");
    sqlx::query(
        "UPDATE public.deletion_job SET state='deleting.fenced',fenced_at=now() WHERE id=$1",
    )
    .bind(job)
    .execute(db)
    .await
    .expect("job fenced");
    assert!(!resumed(db, org.id, job).await, "terminal for the flag");
    assert!(flag(db, job).await);

    // A project job of the same organization.
    let org = organization(db).await;
    let project: Uuid = sqlx::query_scalar(
        "INSERT INTO public.project (organization_id,name,timezone) VALUES ($1,'Site','UTC') RETURNING id",
    )
    .bind(org.id)
    .fetch_one(db)
    .await
    .expect("project");
    let job = crate::lifecycle::schedule(db, ("project", project), Some(org.owner))
        .await
        .expect("project deletion");
    assert!(!resumed(db, org.id, job).await, "project job");
}

async fn races(db: &PgPool) {
    // Cancel first: resumed waits for the job lock, then sees `cancelled`.
    let (org, job) = flagged(db).await;
    let cancelling = cancel_open(db, org, job).await;
    let waiting = resumed_behind(db, org, job).await;
    cancelling.commit().await.expect("commit cancel");
    assert!(!waiting.await.expect("resumed task"), "cancel won");
    assert_eq!(job_state(db, job).await, "cancelled");
    assert!(flag(db, job).await, "cancel sees the flag: resume is due");

    // Resumed first: cancel waits and then finds the flag already reset.
    let (org, job) = flagged(db).await;
    let mut resuming = session_as(db, "cp_api").await;
    let reset: bool = sqlx::query_scalar("SELECT public.lifecycle_subscription_resumed($1,$2)")
        .bind(org.id)
        .bind(job)
        .fetch_one(&mut *resuming)
        .await
        .expect("resumed");
    assert!(reset);
    let name = format!("s4_cancel_{}", job.simple());
    let pool = db.clone();
    let tag = name.clone();
    let cancelling = tokio::spawn(async move {
        let mut tx = session_as(&pool, "cp_api").await;
        sqlx::query("SELECT set_config('application_name',$1,true)")
            .bind(tag)
            .execute(&mut *tx)
            .await
            .expect("tag");
        sqlx::query("SELECT public.lifecycle_cancel($1,$2)")
            .bind(job)
            .bind(org.owner)
            .execute(&mut *tx)
            .await
            .expect("cancel after resumed");
        tx.commit().await.expect("commit cancel");
    });
    wait_blocked(db, &name).await;
    resuming.commit().await.expect("commit resumed");
    cancelling.await.expect("cancel task");
    assert_eq!(job_state(db, job).await, "cancelled");
    assert!(
        !flag(db, job).await,
        "cancel must not resume what the owner resumed"
    );

    // A fence-shaped transition (the body is 4-06's): same job lock, it wins.
    let (org, job) = flagged(db).await;
    let mut fencing = db.begin().await.expect("fence tx");
    sqlx::query("SELECT id FROM public.deletion_job WHERE id=$1 FOR UPDATE")
        .bind(job)
        .execute(&mut *fencing)
        .await
        .expect("fence job lock");
    let waiting = resumed_behind(db, org, job).await;
    for sql in [
        "UPDATE public.deletion_job SET state='deleting.fenced',fenced_at=now() WHERE id=$1",
        "UPDATE public.organization SET lifecycle_state='deleting.fenced',fenced_at=now() \
         WHERE id=(SELECT organization_id FROM public.deletion_job WHERE id=$1)",
    ] {
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(job)
            .execute(&mut *fencing)
            .await
            .expect("fence");
    }
    fencing.commit().await.expect("commit fence");
    assert!(!waiting.await.expect("resumed task"), "fence won");
    assert!(flag(db, job).await, "the fence keeps the flag");
}

async fn foreign_roles(db: &PgPool) {
    let (org, job) = flagged(db).await;
    let call = "SELECT public.lifecycle_subscription_resumed($1,$2)";
    for role in FOREIGN_ROLES {
        let mut tx = session_as(db, role).await;
        let denied = sqlx::query(call)
            .bind(org.id)
            .bind(job)
            .execute(&mut *tx)
            .await
            .expect_err("EXECUTE is cp_api's only");
        let (code, message) = failure(denied);
        assert_eq!(code, INSUFFICIENT_PRIVILEGE, "{role}");
        assert!(message.contains("permission denied"), "{role}: {message}");
    }
    let executors: Vec<String> = sqlx::query_scalar(
        "SELECT r.rolname::text FROM pg_roles r WHERE r.rolname !~ '^pg_' AND NOT r.rolsuper \
         AND has_function_privilege(r.oid,'public.lifecycle_subscription_resumed(uuid,uuid)','EXECUTE') ORDER BY 1",
    )
    .fetch_all(db)
    .await
    .expect("executors");
    assert_eq!(
        executors,
        ["cp_api", "cp_owner"],
        "owner and cp_api only, no PUBLIC"
    );

    // A granted foreign session still fails the session_user guard.
    let grant =
        "GRANT EXECUTE ON FUNCTION public.lifecycle_subscription_resumed(uuid,uuid) TO cp_janitor";
    let mut tx = db.begin().await.expect("grant tx");
    sqlx::query(grant).execute(&mut *tx).await.expect("grant");
    sqlx::raw_sql("SET LOCAL SESSION AUTHORIZATION cp_janitor")
        .execute(&mut *tx)
        .await
        .expect("cp_janitor");
    let guarded = sqlx::query(call)
        .bind(org.id)
        .bind(job)
        .execute(&mut *tx)
        .await
        .expect_err("session_user guard");
    assert_eq!(
        failure(guarded),
        (
            INSUFFICIENT_PRIVILEGE.into(),
            "unauthorized function caller".into()
        )
    );
    drop(tx);

    // cp_api itself has no direct write on the flag.
    let mut tx = session_as(db, "cp_api").await;
    let direct = sqlx::query(
        "UPDATE public.deletion_job SET subscription_cancel_by_deletion=false WHERE id=$1",
    )
    .bind(job)
    .execute(&mut *tx)
    .await
    .expect_err("no U deletion_job for cp_api");
    assert_eq!(failure(direct).0, INSUFFICIENT_PRIVILEGE);
    drop(tx);
    assert!(flag(db, job).await, "no foreign call changed the flag");
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn subscription_resumed_flag_cases() {
    let database = Database::new().await;
    let db = &database.admin;
    repeat_and_wrong_targets(db).await;
    stale_and_terminal(db).await;
    races(db).await;
    foreign_roles(db).await;
}

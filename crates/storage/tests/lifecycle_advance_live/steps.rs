//! The runner's side of a deletion after the fence: its own column writes
//! (`fence_acked_at`, `verification`, the purge of memberships) and the
//! `lifecycle_advance` call, each as `cp_deletion_runner`; and what the step
//! leaves behind, read by the fixture superuser.

use crate::lifecycle::{failure, session_as};
use crate::seed::{RUNNER, Refusal};
use sqlx::PgPool;
use uuid::Uuid;

pub const ADVANCE: &str = "SELECT public.lifecycle_advance($1,$2)";
pub const PURGING: &str = "deleting.purging";
pub const VERIFYING: &str = "deleting.verifying";
pub const DELETED: &str = "deleted";
pub const NOT_ACKED: (&str, &str) = ("MLK01", "fence_not_acked");
pub const NO_PROOF: (&str, &str) = ("MLK01", "verification_missing");
pub const BAD_TARGET: (&str, &str) = ("22023", "invalid lifecycle transition");

pub async fn advance(db: &PgPool, job: Uuid, to: &str) -> Result<i64, Refusal> {
    let mut tx = session_as(db, RUNNER).await;
    let advanced = sqlx::query_scalar(ADVANCE)
        .bind(job)
        .bind(to)
        .fetch_one(&mut *tx)
        .await;
    match advanced {
        Ok(seq) => {
            tx.commit().await.expect("commit advance");
            Ok(seq)
        }
        Err(error) => Err(failure(error)),
    }
}

async fn as_runner(db: &PgPool, sql: &'static str, id: Uuid) {
    let mut tx = session_as(db, RUNNER).await;
    sqlx::query(sql)
        .bind(id)
        .execute(&mut *tx)
        .await
        .expect(sql);
    tx.commit().await.expect("commit runner write");
}

/// The journal has seen the registry entry (ADR-0007 p. 5).
pub async fn ack(db: &PgPool, job: Uuid) {
    as_runner(
        db,
        "UPDATE public.deletion_job SET fence_acked_at=now() WHERE id=$1",
        job,
    )
    .await;
}

/// The check found nothing; its proof is on the job (ADR-0007 p. 12).
/// `lifecycle_advance` only needs a proof to be present; its shape is 4-06 S18's.
pub async fn prove(db: &PgPool, job: Uuid) {
    as_runner(
        db,
        "UPDATE public.deletion_job SET verification='{\"rows_left\":0}'::jsonb WHERE id=$1",
        job,
    )
    .await;
}

/// control_plane_purge of an organization: memberships and the name go.
pub async fn purge_organization(db: &PgPool, org: Uuid) {
    as_runner(
        db,
        "DELETE FROM public.membership WHERE organization_id=$1",
        org,
    )
    .await;
    as_runner(
        db,
        "UPDATE public.organization SET name=NULL WHERE id=$1",
        org,
    )
    .await;
}

/// fenced -> purging -> verifying with the ack and the proof in place.
pub async fn to_verifying(db: &PgPool, job: Uuid) {
    ack(db, job).await;
    advance(db, job, PURGING).await.expect("purging");
    advance(db, job, VERIFYING).await.expect("verifying");
    prove(db, job).await;
}

/// An account deleted after the fence: anonymised in place (ADR-0003 p. 16).
pub async fn anonymise(db: &PgPool, user: Uuid) {
    sqlx::query(
        "UPDATE public.user SET state='deleted',email=NULL,email_canonical=NULL,name=NULL,deleted_at=now() WHERE id=$1",
    )
    .bind(user)
    .execute(db)
    .await
    .expect("anonymised user");
}

/// `(user_id, kind, state)` of the deleted letters of the job, no address and
/// no budget HMAC asserted on the way.
pub async fn letters(db: &PgPool, job: Uuid) -> Vec<(Uuid, String, String)> {
    let rows: Vec<(Uuid, String, String, bool)> = sqlx::query_as(
        "SELECT user_id,kind,state,recipient IS NULL AND recipient_limit_hmac IS NULL \
         FROM public.notification_outbox WHERE deletion_job_id=$1 ORDER BY user_id",
    )
    .bind(job)
    .fetch_all(db)
    .await
    .expect("letters");
    assert!(
        rows.iter().all(|row| row.3),
        "a deleted letter carries no address: {rows:?}"
    );
    rows.into_iter()
        .map(|(user, kind, state, _)| (user, kind, state))
        .collect()
}

/// `(state, purged_at set, completed_at set, notify_user_ids, target_name, last_error)`.
pub type JobRow = (
    String,
    bool,
    bool,
    Option<Vec<Uuid>>,
    Option<String>,
    Option<String>,
);

pub async fn job(db: &PgPool, job: Uuid) -> JobRow {
    sqlx::query_as(
        "SELECT state,purged_at IS NOT NULL,completed_at IS NOT NULL,notify_user_ids,target_name,last_error \
         FROM public.deletion_job WHERE id=$1",
    )
    .bind(job)
    .fetch_one(db)
    .await
    .expect("job")
}

/// `(lifecycle_state, deleted_at set)` of the project or organization.
pub async fn entity(db: &PgPool, table: &str, id: Uuid) -> (String, bool) {
    let sql = match table {
        "project" => {
            "SELECT lifecycle_state,deleted_at IS NOT NULL FROM public.project WHERE id=$1"
        }
        _ => "SELECT lifecycle_state,deleted_at IS NOT NULL FROM public.organization WHERE id=$1",
    };
    sqlx::query_as(sql)
        .bind(id)
        .fetch_one(db)
        .await
        .expect("entity")
}

/// `(lifecycle_seq, event, has a copy row)` of the job's lifecycle events.
pub async fn events(db: &PgPool, job: Uuid) -> Vec<(i64, String, bool)> {
    sqlx::query_as(
        "SELECT e.lifecycle_seq,e.event,EXISTS (SELECT 1 FROM public.registry_copy_outbox c WHERE c.lifecycle_seq=e.lifecycle_seq) \
         FROM public.lifecycle_event e WHERE e.deletion_job_id=$1 ORDER BY e.lifecycle_seq",
    )
    .bind(job)
    .fetch_all(db)
    .await
    .expect("events")
}

//! Rows a restored copy may hold — letters, provider calls, deletion jobs —
//! written and read back by the fixture's superuser.

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

pub async fn user(db: &PgPool) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO public.user (email,email_canonical,name) VALUES ($1,$1,'Restore') RETURNING id",
    )
    .bind(format!("restore-{}@example.test", Uuid::new_v4().simple()))
    .fetch_one(db)
    .await
    .expect("user")
}

/// An organization owned by `owner`: the owner check runs at COMMIT.
pub async fn organization(db: &PgPool, owner: Uuid) -> Uuid {
    let mut tx = db.begin().await.expect("seed tx");
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO public.organization (name,created_by,trial_eligible) VALUES ('Restore',$1,true) RETURNING id",
    )
    .bind(owner)
    .fetch_one(&mut *tx)
    .await
    .expect("organization");
    sqlx::query(
        "INSERT INTO public.membership (organization_id,user_id,role) VALUES ($1,$2,'owner')",
    )
    .bind(id)
    .bind(owner)
    .execute(&mut *tx)
    .await
    .expect("owner");
    tx.commit().await.expect("seed commit");
    id
}

/// An organization deletion job in `state`, as the restored copy left it.
pub async fn deletion_job(db: &PgPool, organization: Uuid, state: &str) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO public.deletion_job (kind,organization_id,state,lifecycle_seq,purge_after) VALUES ('organization',$1,$2,1,now()+interval '7 days') RETURNING id",
    )
    .bind(organization)
    .bind(state)
    .fetch_one(db)
    .await
    .expect("deletion job")
}

/// A provider call; a `done` one carries its moment.
pub async fn provider_call(
    db: &PgPool,
    organization: Uuid,
    job: Option<Uuid>,
    kind: &str,
    state: &str,
) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO public.provider_outbox (organization_id,deletion_job_id,kind,provider,provider_ref,state,done_at) VALUES ($1,$2,$3,'test','sub_restore',$4,CASE WHEN $4='done' THEN now() END) RETURNING id",
    )
    .bind(organization)
    .bind(job)
    .bind(kind)
    .bind(state)
    .fetch_one(db)
    .await
    .expect("provider call")
}

pub async fn provider_state(db: &PgPool, id: Uuid) -> String {
    sqlx::query_scalar("SELECT state FROM public.provider_outbox WHERE id=$1")
        .bind(id)
        .fetch_one(db)
        .await
        .expect("provider state")
}

/// A user letter queued at `created_at`; the address is kept on the row
/// only so that the terminal trigger's clearing shows.
pub async fn letter(db: &PgPool, user: Uuid, state: &str, created_at: DateTime<Utc>) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO public.notification_outbox (kind,user_id,recipient,recipient_limit_hmac,state,created_at,sent_at) VALUES ('email_change.notice',$1,'old@example.test',decode(repeat('ab',32),'hex'),$2,$3,CASE WHEN $2='sent' THEN $3 END) RETURNING id",
    )
    .bind(user)
    .bind(state)
    .bind(created_at)
    .fetch_one(db)
    .await
    .expect("letter")
}

pub async fn letter_state(db: &PgPool, id: Uuid) -> (String, Option<String>) {
    sqlx::query_as("SELECT state,recipient FROM public.notification_outbox WHERE id=$1")
        .bind(id)
        .fetch_one(db)
        .await
        .expect("letter state")
}

/// The registry copy applied since the restore began (`registry reconcile`).
pub async fn reconcile_event(db: &PgPool) {
    sqlx::query(
        "INSERT INTO public.operator_event (actor_kind,target_type,action,details) VALUES ('operator','system','registry.reconcile','{}'::jsonb)",
    )
    .execute(db)
    .await
    .expect("reconcile event");
}

/// Paused jobs, by name.
pub async fn pauses(db: &PgPool) -> Vec<String> {
    sqlx::query_scalar("SELECT job FROM public.maintenance_pause ORDER BY job")
        .fetch_all(db)
        .await
        .expect("pauses")
}

async fn restore_events(db: &PgPool) -> Vec<Value> {
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT details::text FROM public.operator_event WHERE action='restore.run' ORDER BY at,id",
    )
    .fetch_all(db)
    .await
    .expect("restore events");
    rows.iter()
        .map(|row| serde_json::from_str(row).expect("details"))
        .collect()
}

/// `details.step` of every `restore.run` row, oldest first.
pub async fn steps(db: &PgPool) -> Vec<String> {
    restore_events(db)
        .await
        .iter()
        .map(|event| event["step"].as_str().expect("step").to_owned())
        .collect()
}

/// The rows of one step, oldest first.
pub async fn step_details(db: &PgPool, step: &str) -> Vec<Value> {
    restore_events(db)
        .await
        .into_iter()
        .filter(|event| event["step"] == step)
        .collect()
}

/// The registry copy holds the deletion of `user`'s account.
pub async fn account_deleted(db: &PgPool, user: Uuid, seq: i64) {
    sqlx::query(
        "INSERT INTO public.deletion_registry (registry_seq,id,kind,user_id) VALUES ($1,gen_random_uuid(),'user',$2)",
    )
    .bind(seq)
    .bind(user)
    .execute(db)
    .await
    .expect("registry entry");
}

/// Letters of `kind` queued for `user`.
pub async fn letters(db: &PgPool, user: Uuid, kind: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM public.notification_outbox WHERE user_id=$1 AND kind=$2",
    )
    .bind(user)
    .bind(kind)
    .fetch_one(db)
    .await
    .expect("letters")
}

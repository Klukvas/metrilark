//! Rows and calls of the fence cases: projects with keys, members, the
//! runner's two functions and the state they leave behind.
//!
//! Rows are written by the fixture superuser; every lifecycle call runs under
//! `SET LOCAL SESSION AUTHORIZATION`, so `session_user` is the role the
//! function guard checks.

use crate::lifecycle::{Org, failure, session_as};
use sqlx::PgPool;
use uuid::Uuid;

pub const RUNNER: &str = "cp_deletion_runner";
pub const FENCE: &str = "SELECT public.lifecycle_fence($1)";
pub const CANCEL_FROM_COPY: &str =
    "SELECT public.lifecycle_cancel_from_copy($1,$2,$3::timestamptz)";
pub const INVALID_STATE: (&str, &str) = ("MLK01", "invalid_lifecycle_state");
pub const NOT_DUE: (&str, &str) = ("MLK01", "fence_not_due");
pub const HELD: (&str, &str) = ("MLK01", "fence_held");
/// Base32 alphabet of public identifiers (no i, l, o, u).
const ID_ALPHABET: &[u8] = b"0123456789abcdefghjkmnpqrstvwxyz";

pub type Refusal = (String, String);

pub fn refused<T>(expected: (&str, &str)) -> Result<T, Refusal> {
    Err((expected.0.to_owned(), expected.1.to_owned()))
}

pub async fn member(db: &PgPool, org: Org, role: &str) -> Uuid {
    let user: Uuid = sqlx::query_scalar(
        "INSERT INTO public.user (email,email_canonical,name) VALUES ($1,$1,'Member') RETURNING id",
    )
    .bind(format!("fence-{}@example.test", Uuid::new_v4().simple()))
    .fetch_one(db)
    .await
    .expect("user");
    sqlx::query("INSERT INTO public.membership (organization_id,user_id,role) VALUES ($1,$2,$3)")
        .bind(org.id)
        .bind(user)
        .bind(role)
        .execute(db)
        .await
        .expect("membership");
    user
}

fn public_identifier() -> String {
    let random = Uuid::new_v4().as_u128();
    let tail: String = (0..33)
        .map(|index| char::from(ID_ALPHABET[((random >> (index % 25 * 5)) & 31) as usize]))
        .collect();
    format!("mlk_prod_pk_{tail}")
}

/// A project with one environment, one backend key and one public identifier.
pub async fn project(db: &PgPool, org: Org, name: &str) -> Uuid {
    let project: Uuid = sqlx::query_scalar(
        "INSERT INTO public.project (organization_id,name,timezone) VALUES ($1,$2,'UTC') RETURNING id",
    )
    .bind(org.id)
    .bind(name)
    .fetch_one(db)
    .await
    .expect("project");
    let environment: Uuid = sqlx::query_scalar(
        "INSERT INTO public.environment (project_id,kind,hostname_filter_enabled) VALUES ($1,'production',true) RETURNING id",
    )
    .bind(project)
    .fetch_one(db)
    .await
    .expect("environment");
    sqlx::query(
        "INSERT INTO public.backend_key (environment_id,prefix,secret_hash,display_suffix) \
         VALUES ($1,'mlk_prod_sk_',public.gen_random_bytes(32),'abcd')",
    )
    .bind(environment)
    .execute(db)
    .await
    .expect("backend key");
    sqlx::query("INSERT INTO public.public_identifier (environment_id,value) VALUES ($1,$2)")
        .bind(environment)
        .bind(public_identifier())
        .execute(db)
        .await
        .expect("public identifier");
    project
}

/// The cancel window is over.
pub async fn due_now(db: &PgPool, job: Uuid) {
    sqlx::query(
        "UPDATE public.deletion_job SET purge_after=now() - interval '1 minute' WHERE id=$1",
    )
    .bind(job)
    .execute(db)
    .await
    .expect("window over");
}

pub async fn fence(db: &PgPool, job: Uuid) -> Result<i64, Refusal> {
    let mut tx = session_as(db, RUNNER).await;
    let fenced = sqlx::query_scalar(FENCE)
        .bind(job)
        .fetch_one(&mut *tx)
        .await;
    match fenced {
        Ok(seq) => {
            tx.commit().await.expect("commit fence");
            Ok(seq)
        }
        Err(error) => Err(failure(error)),
    }
}

pub async fn cancel_from_copy(db: &PgPool, job: Uuid, seq: i64, at: &str) -> Result<(), Refusal> {
    let mut tx = session_as(db, RUNNER).await;
    let applied = sqlx::query(CANCEL_FROM_COPY)
        .bind(job)
        .bind(seq)
        .bind(at)
        .execute(&mut *tx)
        .await;
    match applied {
        Ok(_) => {
            tx.commit().await.expect("commit cancel from copy");
            Ok(())
        }
        Err(error) => Err(failure(error)),
    }
}

/// A key deletion of the project, requested by an owner through the API body.
pub async fn property_keys(db: &PgPool, project: Uuid, actor: Uuid) -> Uuid {
    let mut tx = session_as(db, "cp_api").await;
    let job = sqlx::query_scalar(
        "SELECT deletion_job_id FROM public.property_keys_delete_request($1,ARRAY['plan_tier'],$2)",
    )
    .bind(project)
    .bind(actor)
    .fetch_one(&mut *tx)
    .await
    .expect("property key deletion");
    tx.commit().await.expect("commit key deletion");
    job
}

pub async fn state(db: &PgPool, job: Uuid) -> String {
    sqlx::query_scalar("SELECT state FROM public.deletion_job WHERE id=$1")
        .bind(job)
        .fetch_one(db)
        .await
        .expect("job state")
}

/// `(notify_user_ids, target_name)` the fence fixed for the deleted letter.
pub async fn recipients(db: &PgPool, job: Uuid) -> (Option<Vec<Uuid>>, Option<String>) {
    sqlx::query_as("SELECT notify_user_ids,target_name FROM public.deletion_job WHERE id=$1")
        .bind(job)
        .fetch_one(db)
        .await
        .expect("recipients")
}

/// Registry entries of the organization, `(kind, id)` in `registry_seq` order.
pub async fn registry(db: &PgPool, org: Org) -> Vec<(String, Uuid)> {
    sqlx::query_as(
        "SELECT kind,id FROM public.deletion_registry WHERE organization_id=$1 AND kind IN ('project','organization') ORDER BY registry_seq",
    )
    .bind(org.id)
    .fetch_all(db)
    .await
    .expect("registry")
}

/// `(revoke_reason, secret kept)` of the project's backend keys and
/// `revoke_reason` of its public identifiers.
pub async fn keys(
    db: &PgPool,
    project: Uuid,
) -> (Vec<(Option<String>, bool)>, Vec<Option<String>>) {
    let backend = sqlx::query_as(
        "SELECT k.revoke_reason,octet_length(k.secret_hash)=32 FROM public.backend_key k \
         JOIN public.environment e ON e.id=k.environment_id WHERE e.project_id=$1 ORDER BY k.id",
    )
    .bind(project)
    .fetch_all(db)
    .await
    .expect("backend keys");
    let public = sqlx::query_scalar(
        "SELECT i.revoke_reason FROM public.public_identifier i \
         JOIN public.environment e ON e.id=i.environment_id WHERE e.project_id=$1 ORDER BY i.id",
    )
    .bind(project)
    .fetch_all(db)
    .await
    .expect("public identifiers");
    (backend, public)
}

pub async fn audit(db: &PgPool, job: Uuid, action: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM public.audit_event WHERE target_id=$1 AND action=$2 AND actor_kind='system'",
    )
    .bind(job)
    .bind(action)
    .fetch_one(db)
    .await
    .expect("audit")
}

/// `provider_outbox` rows of one kind for the job.
pub async fn provider_calls(db: &PgPool, job: Uuid, kind: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM public.provider_outbox WHERE deletion_job_id=$1 AND kind=$2",
    )
    .bind(job)
    .bind(kind)
    .fetch_one(db)
    .await
    .expect("provider calls")
}

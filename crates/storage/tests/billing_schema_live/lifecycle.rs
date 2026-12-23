//! 4-04 S4 fixture: organizations in a given billing state and lifecycle
//! calls under the session identity their guards check.
//!
//! The fixture pool is a superuser; `SET LOCAL SESSION AUTHORIZATION` makes
//! the role `session_user` for one transaction, exactly what the
//! `session_user = 'cp_api'` guard of each lifecycle function sees.

use sqlx::{AssertSqlSafe, PgPool, Postgres, Transaction};
use uuid::Uuid;

pub const NOT_DUE: &str = "auto_deletion_not_due";
pub const INVALID_STATE: &str = "MLK01";
pub const INSUFFICIENT_PRIVILEGE: &str = "42501";

/// Every role but `cp_api`: none of them may reset the subscription flag.
pub const FOREIGN_ROLES: [&str; 9] = [
    "cp_janitor",
    "cp_operator_cli",
    "cp_readonly",
    "cp_ingest",
    "cp_collector",
    "salt_rotator",
    "ledger_writer",
    "cp_deletion_runner",
    "cp_failover",
];

#[derive(Clone, Copy)]
pub struct Org {
    pub id: Uuid,
    pub owner: Uuid,
}

/// A live provider subscription row (`provider_ref` set).
#[derive(Clone, Copy)]
pub enum Subscription {
    Active,
    ActiveCancelling,
    PastDue { days: i32 },
    Canceled,
    Pending,
}

pub async fn session_as(db: &PgPool, role: &str) -> Transaction<'static, Postgres> {
    assert!(role.chars().all(|c| c.is_ascii_lowercase() || c == '_'));
    let mut tx = db.begin().await.expect("tx");
    sqlx::raw_sql(AssertSqlSafe(format!(
        "SET LOCAL SESSION AUTHORIZATION {role}"
    )))
    .execute(&mut *tx)
    .await
    .expect("session authorization");
    tx
}

pub async fn organization(db: &PgPool) -> Org {
    let mut tx = db.begin().await.expect("seed tx");
    let owner: Uuid = sqlx::query_scalar(
        "INSERT INTO public.user (email,email_canonical,name) VALUES ($1,$1,'Lifecycle') RETURNING id",
    )
    .bind(format!("lifecycle-{}@example.test", Uuid::new_v4().simple()))
    .fetch_one(&mut *tx)
    .await
    .expect("user");
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO public.organization (name,created_by,trial_eligible) VALUES ('Lifecycle',$1,true) RETURNING id",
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
    Org { id, owner }
}

/// The row a webhook would have written; the provider is always `fake`.
pub async fn subscribe(db: &PgPool, org: Org, kind: Subscription) {
    let (state, cancelling, past_due_days) = match kind {
        Subscription::Active => ("active", false, None),
        Subscription::ActiveCancelling => ("active", true, None),
        Subscription::PastDue { days } => ("past_due", false, Some(days)),
        Subscription::Canceled => ("canceled", false, None),
        Subscription::Pending => ("pending", false, None),
    };
    sqlx::query(
        "INSERT INTO public.subscription (organization_id,plan_id,state,past_due_since,current_period_end,canceled_at,cancel_at_period_end,provider,provider_ref) \
         VALUES ($1,'paid_1m',$2,now() - make_interval(days => $3),now() + interval '20 days', \
                 CASE WHEN $2 = 'canceled' THEN now() - interval '1 day' END,$4,'fake',$5)",
    )
    .bind(org.id)
    .bind(state)
    .bind(past_due_days)
    .bind(cancelling)
    .bind(format!("sub_{}", org.id.simple()))
    .execute(db)
    .await
    .expect("subscription");
}

/// Organization labels relative to now, in days (`None` keeps NULL).
pub async fn unpaid(
    db: &PgPool,
    org: Org,
    unpaid_days: Option<i32>,
    kept_days: Option<i32>,
    warned_days: Option<i32>,
) {
    sqlx::query(
        "UPDATE public.organization SET \
           unpaid_since = now() - make_interval(days => $2), \
           data_kept_at = now() - make_interval(days => $3), \
           autodelete_warned_at = now() - make_interval(days => $4) \
         WHERE id = $1",
    )
    .bind(org.id)
    .bind(unpaid_days)
    .bind(kept_days)
    .bind(warned_days)
    .execute(db)
    .await
    .expect("billing labels");
}

/// Due by every rule: 100 days unpaid, the letter 40 days ago.
pub async fn due(db: &PgPool, org: Org) {
    unpaid(db, org, Some(100), None, Some(40)).await;
}

pub async fn schedule(
    db: &PgPool,
    target: (&str, Uuid),
    actor: Option<Uuid>,
) -> Result<Uuid, (String, String)> {
    let mut tx = session_as(db, "cp_api").await;
    let scheduled =
        sqlx::query_scalar("SELECT deletion_job_id FROM public.lifecycle_schedule($1,$2,$3)")
            .bind(target.0)
            .bind(target.1)
            .bind(actor)
            .fetch_one(&mut *tx)
            .await;
    match scheduled {
        Ok(job) => {
            tx.commit().await.expect("commit schedule");
            Ok(job)
        }
        Err(error) => Err(failure(error)),
    }
}

pub async fn request(db: &PgPool, org: Org) -> Uuid {
    schedule(db, ("organization", org.id), Some(org.owner))
        .await
        .expect("owner requests deletion")
}

pub async fn cancel(db: &PgPool, org: Org, job: Uuid) {
    let mut tx = session_as(db, "cp_api").await;
    sqlx::query("SELECT public.lifecycle_cancel($1,$2)")
        .bind(job)
        .bind(org.owner)
        .execute(&mut *tx)
        .await
        .expect("owner cancels deletion");
    tx.commit().await.expect("commit cancel");
}

pub async fn resumed(db: &PgPool, org: Uuid, job: Uuid) -> bool {
    let mut tx = session_as(db, "cp_api").await;
    let reset = sqlx::query_scalar("SELECT public.lifecycle_subscription_resumed($1,$2)")
        .bind(org)
        .bind(job)
        .fetch_one(&mut *tx)
        .await
        .expect("resumed");
    tx.commit().await.expect("commit resumed");
    reset
}

pub async fn flag(db: &PgPool, job: Uuid) -> bool {
    sqlx::query_scalar(
        "SELECT subscription_cancel_by_deletion FROM public.deletion_job WHERE id=$1",
    )
    .bind(job)
    .fetch_one(db)
    .await
    .expect("job flag")
}

/// `(deletion_job_id, kind, provider, provider_ref, state)` of the org's outbox.
pub async fn outbox(db: &PgPool, org: Org) -> Vec<(Option<Uuid>, String, String, String, String)> {
    sqlx::query_as(
        "SELECT deletion_job_id,kind,provider,provider_ref,state FROM public.provider_outbox \
         WHERE organization_id=$1 ORDER BY created_at,id",
    )
    .bind(org.id)
    .fetch_all(db)
    .await
    .expect("outbox")
}

pub async fn jobs(db: &PgPool, org: Org) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM public.deletion_job WHERE organization_id=$1")
        .bind(org.id)
        .fetch_one(db)
        .await
        .expect("jobs")
}

/// `(sqlstate, message)` of a database error.
pub fn failure(error: sqlx::Error) -> (String, String) {
    let database = error.as_database_error().expect("database error");
    (
        database.code().expect("sqlstate").into_owned(),
        database.message().to_owned(),
    )
}

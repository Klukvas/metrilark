//! 4-06 S6: the ready `lifecycle_cancel_operator` and
//! `lifecycle_fence_break_glass` bodies on a live migrated control plane
//! (`scripts/ci.sh --only integration`); the CLI's copy PUT through
//! `PgOperator` is S15's (`cli_side`).
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod cli_side;
#[path = "../billing_schema_live/fixture.rs"]
mod fixture;
#[allow(dead_code)]
#[path = "../billing_schema_live/lifecycle.rs"]
mod lifecycle;
#[allow(dead_code)]
#[path = "../lifecycle_fence_live/seed.rs"]
mod seed;

use fixture::Database;
use lifecycle::{Subscription, failure, organization, request, schedule, session_as, subscribe};
use seed::{
    HELD, INVALID_STATE, NOT_DUE, Refusal, due_now, fence, keys, project, provider_calls,
    recipients, refused, state,
};
use sqlx::PgPool;
use uuid::Uuid;

const OPERATOR: &str = "cp_operator_cli";
const CANCEL: &str = "SELECT public.lifecycle_cancel_operator($1,$2) AS lifecycle_seq";
const BREAK_GLASS: &str = "SELECT public.lifecycle_fence_break_glass($1,$2,$3) AS registry_seq";
const NOT_CANCELLABLE: (&str, &str) = ("MLK02", "deletion_not_cancellable");
const NO_REQUEST: (&str, &str) = ("22023", "request_ref required");
const NO_REASON: (&str, &str) = ("22023", "operator reason required");
/// Every product role but the operator CLI.
const FOREIGN_ROLES: [&str; 9] = [
    "cp_api",
    "cp_janitor",
    "cp_deletion_runner",
    "cp_readonly",
    "cp_ingest",
    "cp_collector",
    "salt_rotator",
    "ledger_writer",
    "cp_failover",
];

async fn operator_call(
    db: &PgPool,
    role: &str,
    sql: &'static str,
    binds: (&str, Uuid, Option<&str>),
) -> Result<i64, Refusal> {
    let mut tx = session_as(db, role).await;
    let query = if sql == CANCEL {
        sqlx::query_scalar(sql).bind(binds.1).bind(binds.2)
    } else {
        sqlx::query_scalar(sql)
            .bind(binds.0)
            .bind(binds.1)
            .bind(binds.2)
    };
    match query.fetch_one(&mut *tx).await {
        Ok(seq) => {
            tx.commit().await.expect("commit operator call");
            Ok(seq)
        }
        Err(error) => Err(failure(error)),
    }
}

async fn break_glass(
    db: &PgPool,
    kind: &str,
    target: Uuid,
    request_ref: Option<&str>,
) -> Result<i64, Refusal> {
    operator_call(db, OPERATOR, BREAK_GLASS, (kind, target, request_ref)).await
}

async fn cancel(db: &PgPool, job: Uuid, reason: Option<&str>) -> Result<i64, Refusal> {
    operator_call(db, OPERATOR, CANCEL, ("", job, reason)).await
}

/// `(action, details->>key)` of the job's operator events.
async fn operator_events(db: &PgPool, job: Uuid, key: &str) -> Vec<(String, Option<String>)> {
    sqlx::query_as(
        "SELECT action,details->>$2 FROM public.operator_event WHERE target_id=$1 ORDER BY at,id",
    )
    .bind(job)
    .bind(key)
    .fetch_all(db)
    .await
    .expect("operator events")
}

/// `(action, actor_kind)` of the job's audit rows after the request.
async fn audit_rows(db: &PgPool, job: Uuid) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT action,actor_kind FROM public.audit_event WHERE target_id=$1 AND action NOT LIKE '%deletion_requested' ORDER BY action",
    )
    .bind(job)
    .fetch_all(db)
    .await
    .expect("audit")
}

fn pairs(rows: &[(&str, &str)]) -> Vec<(String, String)> {
    rows.iter()
        .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
        .collect()
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn break_glass_fence_queues_subscription_cancel() {
    let database = Database::new().await;
    let db = &database.admin;

    // Inside the window: the written request skips it.
    let org = organization(db).await;
    subscribe(db, org, Subscription::Active).await;
    let job = request(db, org).await;
    let seq = break_glass(db, "organization", org.id, Some("REQ-2026-17"))
        .await
        .expect("break-glass");
    assert_eq!(state(db, job).await, "deleting.fenced");
    assert_eq!(
        provider_calls(db, job, "cancel_now").await,
        1,
        "the same row as the runner's fence"
    );
    assert_eq!(
        recipients(db, job).await,
        (Some(vec![org.owner]), Some("Lifecycle".to_owned()))
    );
    assert_eq!(
        operator_events(db, job, "request_ref").await,
        [(
            "deletion.break_glass".to_owned(),
            Some("REQ-2026-17".to_owned())
        )]
    );
    let audit = pairs(&[
        ("operator.break_glass_deletion", "operator"),
        ("organization.deletion_fenced", "operator"),
    ]);
    assert_eq!(audit_rows(db, job).await, audit);
    let window_closed: bool =
        sqlx::query_scalar("SELECT purge_after<=now() FROM public.deletion_job WHERE id=$1")
            .bind(job)
            .fetch_one(db)
            .await
            .expect("window");
    assert!(window_closed, "cancellable_until is the break-glass moment");
    assert_eq!(
        seed::cancel_from_copy(db, job, i64::MAX, "2026-12-01T10:00:00Z").await,
        refused(INVALID_STATE)
    );

    // A repeat answers the same entry and changes nothing.
    assert_eq!(
        break_glass(db, "organization", org.id, Some("REQ-2026-17")).await,
        Ok(seq)
    );
    assert_eq!(provider_calls(db, job, "cancel_now").await, 1);
    assert_eq!(operator_events(db, job, "request_ref").await.len(), 1);
    assert_eq!(audit_rows(db, job).await, audit);

    // A project: its keys are revoked with the project reason.
    let other = organization(db).await;
    let site = project(db, other, "Leak").await;
    let job = schedule(db, ("project", site), Some(other.owner))
        .await
        .expect("project request");
    break_glass(db, "project", site, Some("REQ-2026-18"))
        .await
        .expect("project break-glass");
    assert_eq!(state(db, job).await, "deleting.fenced");
    assert_eq!(
        keys(db, site).await,
        (
            vec![(Some("project_deletion".to_owned()), true)],
            vec![Some("project_deletion".to_owned())]
        )
    );
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn break_glass_requires_request_ref() {
    let database = Database::new().await;
    let db = &database.admin;
    let org = organization(db).await;
    let site = project(db, org, "Request").await;
    let long = "r".repeat(257);
    for request_ref in [None, Some(""), Some("   "), Some(long.as_str())] {
        assert_eq!(
            break_glass(db, "project", site, request_ref).await,
            refused(NO_REQUEST),
            "{request_ref:?}"
        );
    }
    assert_eq!(
        break_glass(db, "project", site, Some("REQ-1")).await,
        refused(INVALID_STATE),
        "nothing requested"
    );
    assert_eq!(
        break_glass(db, "project", Uuid::new_v4(), Some("REQ-1")).await,
        Err(("P0002".to_owned(), "lifecycle target not found".to_owned()))
    );

    let job = schedule(db, ("project", site), Some(org.owner))
        .await
        .expect("request");
    sqlx::query("UPDATE public.deletion_job SET cancel_pending_at=now() WHERE id=$1")
        .bind(job)
        .execute(db)
        .await
        .expect("failed cancel PUT");
    assert_eq!(
        break_glass(db, "project", site, Some("REQ-1")).await,
        refused(NOT_DUE)
    );
    sqlx::query("UPDATE public.deletion_job SET cancel_pending_at=NULL WHERE id=$1")
        .bind(job)
        .execute(db)
        .await
        .expect("pending cleared");
    sqlx::query(
        "INSERT INTO public.registry_hold (registry_seq,kind,organization_id) \
         VALUES (nextval('public.deletion_registry_seq'),'organization',$1)",
    )
    .bind(org.id)
    .execute(db)
    .await
    .expect("hold");
    assert_eq!(
        break_glass(db, "project", site, Some("REQ-1")).await,
        refused(HELD)
    );
    assert_eq!(state(db, job).await, "deleting.scheduled");
    assert!(
        operator_events(db, job, "request_ref").await.is_empty(),
        "a refusal leaves no trace"
    );

    for role in FOREIGN_ROLES {
        let (code, _) = operator_call(db, role, BREAK_GLASS, ("project", site, Some("REQ-1")))
            .await
            .expect_err(role);
        assert_eq!(code, "42501", "{role}");
    }
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn operator_cancel_once_and_audited() {
    let database = Database::new().await;
    let db = &database.admin;

    let org = organization(db).await;
    subscribe(db, org, Subscription::Active).await;
    let job = request(db, org).await;
    assert_eq!(cancel(db, job, Some("  ")).await, refused(NO_REASON));
    let seq = cancel(db, job, Some("owner asked by mail"))
        .await
        .expect("operator cancel");
    assert_eq!(state(db, job).await, "cancelled");
    let (event, copy_rows): (String, i64) = sqlx::query_as(
        "SELECT e.event,(SELECT count(*) FROM public.registry_copy_outbox o WHERE o.lifecycle_seq=e.lifecycle_seq) \
         FROM public.lifecycle_event e WHERE e.lifecycle_seq=$1 AND e.deletion_job_id=$2",
    )
    .bind(seq)
    .bind(job)
    .fetch_one(db)
    .await
    .expect("cancelled event");
    assert_eq!(
        (event.as_str(), copy_rows),
        ("cancelled", 0),
        "the CLI writes the copy before COMMIT"
    );
    assert_eq!(
        operator_events(db, job, "reason").await,
        [(
            "lifecycle.cancel".to_owned(),
            Some("owner asked by mail".to_owned())
        )]
    );
    let audit = pairs(&[("operator.deletion_cancelled", "operator")]);
    assert_eq!(audit_rows(db, job).await, audit);
    assert_eq!(
        provider_calls(db, job, "resume").await,
        1,
        "resume what the deletion set"
    );
    let org_state: String =
        sqlx::query_scalar("SELECT lifecycle_state FROM public.organization WHERE id=$1")
            .bind(org.id)
            .fetch_one(db)
            .await
            .expect("organization");
    assert_eq!(org_state, "active");

    // The repeat: the same number, nothing new.
    assert_eq!(cancel(db, job, Some("owner asked by mail")).await, Ok(seq));
    assert_eq!(operator_events(db, job, "reason").await.len(), 1);
    assert_eq!(audit_rows(db, job).await, audit);
    assert_eq!(provider_calls(db, job, "resume").await, 1);

    // After the window or the fence the operator cannot cancel either.
    let site = project(db, org, "Late").await;
    let job = schedule(db, ("project", site), Some(org.owner))
        .await
        .expect("request");
    due_now(db, job).await;
    assert_eq!(
        cancel(db, job, Some("late")).await,
        refused(NOT_CANCELLABLE)
    );
    fence(db, job).await.expect("fence");
    assert_eq!(
        cancel(db, job, Some("late")).await,
        refused(NOT_CANCELLABLE)
    );
    assert_eq!(
        cancel(db, Uuid::new_v4(), Some("unknown")).await,
        Err(("P0002".to_owned(), "deletion job not found".to_owned()))
    );

    for role in FOREIGN_ROLES {
        let (code, _) = operator_call(db, role, CANCEL, ("", job, Some("x")))
            .await
            .expect_err(role);
        assert_eq!(code, "42501", "{role}");
    }
}

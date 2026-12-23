//! 4-06 S4: the ready `lifecycle_fence` and `lifecycle_cancel_from_copy`
//! bodies on a live migrated control plane (`scripts/ci.sh --only integration`).
//! The runner's copy checks and alerts are S14's; here only the database part.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

#[path = "../billing_schema_live/fixture.rs"]
mod fixture;
#[allow(dead_code)]
#[path = "../billing_schema_live/lifecycle.rs"]
mod lifecycle;
mod race;
mod seed;

use fixture::Database;
use lifecycle::{Subscription, due, organization, request, schedule, session_as, subscribe};
use seed::{
    HELD, INVALID_STATE, NOT_DUE, RUNNER, audit, cancel_from_copy, due_now, fence, keys, member,
    project, property_keys, provider_calls, recipients, refused, registry, state,
};
use uuid::Uuid;

const PERMISSION_DENIED: &str = "42501";
/// Every product role but the runner: none of them may fence or cancel from the copy.
const FOREIGN_ROLES: [&str; 9] = [
    "cp_api",
    "cp_janitor",
    "cp_operator_cli",
    "cp_readonly",
    "cp_ingest",
    "cp_collector",
    "salt_rotator",
    "ledger_writer",
    "cp_failover",
];

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn fence_org_queues_subscription_cancel_once() {
    let database = Database::new().await;
    let db = &database.admin;

    let org = organization(db).await;
    subscribe(db, org, Subscription::Active).await;
    let job = request(db, org).await;
    due_now(db, job).await;
    fence(db, job).await.expect("fence after the window");
    assert_eq!(provider_calls(db, job, "cancel_at_period_end").await, 1);
    assert_eq!(provider_calls(db, job, "cancel_now").await, 1);
    assert_eq!(
        fence(db, job).await,
        refused(INVALID_STATE),
        "a repeat is refused"
    );
    assert_eq!(
        provider_calls(db, job, "cancel_now").await,
        1,
        "repeat: still one row"
    );
    assert_eq!(registry(db, org).await, [("organization".to_owned(), job)]);
    assert_eq!(audit(db, job, "organization.deletion_fenced").await, 1);
    let org_state: String =
        sqlx::query_scalar("SELECT lifecycle_state FROM public.organization WHERE id=$1")
            .bind(org.id)
            .fetch_one(db)
            .await
            .expect("organization");
    assert_eq!(org_state, "deleting.fenced");

    // Two runners at once: one fence, one row.
    let org = organization(db).await;
    subscribe(db, org, Subscription::PastDue { days: 20 }).await;
    let job = request(db, org).await;
    due_now(db, job).await;
    assert_eq!(race::fences_race(db, job).await, refused(INVALID_STATE));
    assert_eq!(provider_calls(db, job, "cancel_now").await, 1);
    assert_eq!(registry(db, org).await.len(), 1);

    // Nothing live at the provider: nothing to cancel.
    for kind in [Subscription::Canceled, Subscription::Pending] {
        let org = organization(db).await;
        subscribe(db, org, kind).await;
        let job = request(db, org).await;
        due_now(db, job).await;
        fence(db, job).await.expect("fence");
        assert_eq!(provider_calls(db, job, "cancel_now").await, 0);
    }
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn fence_rejects_before_purge_after_and_with_cancel_pending() {
    let database = Database::new().await;
    let db = &database.admin;
    let org = organization(db).await;
    let site = project(db, org, "Window").await;
    let job = schedule(db, ("project", site), Some(org.owner))
        .await
        .expect("schedule");

    assert_eq!(fence(db, job).await, refused(NOT_DUE), "inside the window");
    due_now(db, job).await;
    sqlx::query("UPDATE public.deletion_job SET cancel_pending_at=now() WHERE id=$1")
        .bind(job)
        .execute(db)
        .await
        .expect("failed cancel PUT");
    assert_eq!(fence(db, job).await, refused(NOT_DUE), "cancel pending");
    sqlx::query("UPDATE public.deletion_job SET cancel_pending_at=NULL WHERE id=$1")
        .bind(job)
        .execute(db)
        .await
        .expect("pending cleared");
    sqlx::query(
        "INSERT INTO public.registry_hold (registry_seq,kind,organization_id,project_id) \
         VALUES (nextval('public.deletion_registry_seq'),'project',$1,$2)",
    )
    .bind(org.id)
    .bind(site)
    .execute(db)
    .await
    .expect("hold");
    assert_eq!(
        fence(db, job).await,
        refused(HELD),
        "an unconfirmed copy entry"
    );
    let (backend, public) = keys(db, site).await;
    assert_eq!(backend, [(None, true)], "a refusal revokes nothing");
    assert_eq!(public, [None]);
    assert_eq!(state(db, job).await, "deleting.scheduled");
    assert!(registry(db, org).await.is_empty());

    let keys_job = property_keys(db, project(db, org, "Keys").await, org.owner).await;
    assert_eq!(
        fence(db, keys_job).await,
        refused(INVALID_STATE),
        "a key deletion has no fence"
    );
    assert_eq!(
        fence(db, Uuid::new_v4()).await,
        Err(("P0002".to_owned(), "deletion job not found".to_owned()))
    );
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn fence_cancels_active_property_key_jobs() {
    let database = Database::new().await;
    let db = &database.admin;
    let org = organization(db).await;
    let (first, second) = (
        project(db, org, "First").await,
        project(db, org, "Second").await,
    );
    let (first_keys, second_keys) = (
        property_keys(db, first, org.owner).await,
        property_keys(db, second, org.owner).await,
    );

    let job = schedule(db, ("project", first), Some(org.owner))
        .await
        .expect("project");
    due_now(db, job).await;
    fence(db, job).await.expect("project fence");
    assert_eq!(
        state(db, first_keys).await,
        "cancelled",
        "covered by the project entry"
    );
    assert_eq!(
        state(db, second_keys).await,
        "deleting.fenced",
        "another project's keys go on"
    );
    assert_eq!(
        keys(db, first).await,
        (
            vec![(Some("project_deletion".to_owned()), true)],
            vec![Some("project_deletion".to_owned())]
        )
    );
    assert_eq!(keys(db, second).await, (vec![(None, true)], vec![None]));

    let job = schedule(db, ("organization", org.id), Some(org.owner))
        .await
        .expect("organization");
    due_now(db, job).await;
    fence(db, job).await.expect("organization fence");
    assert_eq!(
        state(db, second_keys).await,
        "cancelled",
        "covered by the organization entry"
    );
    assert_eq!(
        keys(db, first).await.0,
        [(Some("project_deletion".to_owned()), true)],
        "already revoked keys keep their reason"
    );
    assert_eq!(
        keys(db, second).await,
        (
            vec![(Some("organization_deletion".to_owned()), true)],
            vec![Some("organization_deletion".to_owned())]
        )
    );
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn fence_fixes_letter_recipients() {
    let database = Database::new().await;
    let db = &database.admin;

    let org = organization(db).await;
    let (owner, admin) = (
        member(db, org, "owner").await,
        member(db, org, "admin").await,
    );
    member(db, org, "viewer").await;
    let site = project(db, org, "Shop").await;
    let job = schedule(db, ("project", site), Some(admin))
        .await
        .expect("admin requests");
    assert_eq!(
        recipients(db, job).await,
        (None, None),
        "nothing fixed before the fence"
    );
    due_now(db, job).await;
    fence(db, job).await.expect("fence");
    let mut expected = vec![org.owner, owner, admin];
    expected.sort();
    assert_eq!(
        recipients(db, job).await,
        (Some(expected), Some("Shop".to_owned()))
    );

    // Auto-deletion: requested by `system`, so only the owners.
    let org = organization(db).await;
    let owner = member(db, org, "owner").await;
    member(db, org, "admin").await;
    due(db, org).await;
    let job = schedule(db, ("organization", org.id), None)
        .await
        .expect("system deletion");
    due_now(db, job).await;
    fence(db, job).await.expect("fence");
    let mut expected = vec![org.owner, owner];
    expected.sort();
    assert_eq!(
        recipients(db, job).await,
        (Some(expected), Some("Lifecycle".to_owned()))
    );
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn cancel_and_fence_serialize_on_job_row() {
    let database = Database::new().await;
    let db = &database.admin;
    race::cancel_and_fence(db, organization(db).await).await;
}

/// `(lifecycle_seq, at matches, copy outbox rows)` of the job's cancelled event.
async fn cancelled_event(db: &sqlx::PgPool, job: Uuid, at: &str) -> Vec<(i64, bool, i64)> {
    sqlx::query_as(
        "SELECT e.lifecycle_seq,e.at=$2::timestamptz,(SELECT count(*) FROM public.registry_copy_outbox o WHERE o.lifecycle_seq=e.lifecycle_seq) \
         FROM public.lifecycle_event e WHERE e.deletion_job_id=$1 AND e.event='cancelled'",
    )
    .bind(job)
    .bind(at)
    .fetch_all(db)
    .await
    .expect("cancelled event")
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn cancel_from_copy_keeps_original_lifecycle_seq() {
    let database = Database::new().await;
    let db = &database.admin;
    let at = "2026-12-01T10:00:00Z";
    let burn = async || -> i64 {
        sqlx::query_scalar("SELECT nextval('public.lifecycle_seq')")
            .fetch_one(db)
            .await
            .expect("burned number")
    };

    let org = organization(db).await;
    subscribe(db, org, Subscription::Active).await;
    let job = request(db, org).await;
    // The API cancel got its number and PUT the object, then lost its COMMIT.
    let seq = burn().await;
    let later = burn().await;
    assert_eq!(cancel_from_copy(db, job, seq, at).await, Ok(()));
    assert_eq!(
        cancelled_event(db, job, at).await,
        [(seq, true, 0)],
        "the copy's number, no outbox row"
    );
    let (job_state, job_seq): (String, i64) =
        sqlx::query_as("SELECT state,lifecycle_seq FROM public.deletion_job WHERE id=$1")
            .bind(job)
            .fetch_one(db)
            .await
            .expect("job");
    assert_eq!((job_state.as_str(), job_seq), ("cancelled", seq));
    assert_eq!(
        provider_calls(db, job, "resume").await,
        1,
        "resume what the deletion set"
    );
    assert_eq!(audit(db, job, "organization.deletion_cancelled").await, 1);

    assert_eq!(
        cancel_from_copy(db, job, seq, at).await,
        Ok(()),
        "a repeat is a no-op"
    );
    assert_eq!(cancelled_event(db, job, at).await.len(), 1);
    assert_eq!(provider_calls(db, job, "resume").await, 1);
    assert_eq!(audit(db, job, "organization.deletion_cancelled").await, 1);
    assert_eq!(
        cancel_from_copy(db, job, later, at).await,
        refused(INVALID_STATE)
    );

    // A project: keys resume; a number not newer than the job's is stale.
    let site = project(db, org, "Copy").await;
    let job = schedule(db, ("project", site), Some(org.owner))
        .await
        .expect("schedule");
    let job_seq: i64 =
        sqlx::query_scalar("SELECT lifecycle_seq FROM public.deletion_job WHERE id=$1")
            .bind(job)
            .fetch_one(db)
            .await
            .expect("job seq");
    assert_eq!(
        cancel_from_copy(db, job, job_seq, at).await,
        Err(("22023".to_owned(), "stale lifecycle event".to_owned()))
    );
    assert_eq!(cancel_from_copy(db, job, burn().await, at).await, Ok(()));
    let suspended: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.backend_key k JOIN public.environment e ON e.id=k.environment_id \
         WHERE e.project_id=$1 AND k.suspended_at IS NOT NULL",
    )
    .bind(site)
    .fetch_one(db)
    .await
    .expect("keys");
    assert_eq!(suspended, 0, "keys back in service");

    // Fenced already: the copy cannot cancel what is being deleted.
    let site = project(db, org, "Fenced").await;
    let job = schedule(db, ("project", site), Some(org.owner))
        .await
        .expect("schedule");
    let seq = burn().await;
    due_now(db, job).await;
    fence(db, job).await.expect("fence");
    assert_eq!(
        cancel_from_copy(db, job, seq, at).await,
        refused(INVALID_STATE)
    );
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn fence_and_cancel_from_copy_execute_only_runner() {
    let database = Database::new().await;
    let db = &database.admin;
    let calls = [
        "SELECT public.lifecycle_fence(gen_random_uuid())",
        "SELECT public.lifecycle_cancel_from_copy(gen_random_uuid(),1,now())",
    ];
    for role in FOREIGN_ROLES {
        for call in calls {
            let mut tx = session_as(db, role).await;
            let error = sqlx::query(call).execute(&mut *tx).await.expect_err(call);
            let (code, message) = lifecycle::failure(error);
            assert_eq!(code, PERMISSION_DENIED, "{role}: {call}");
            assert!(message.contains("permission denied"), "{role}: {message}");
        }
    }
    // The shared fence helper has no EXECUTE at all, not even the runner's.
    for role in FOREIGN_ROLES.into_iter().chain([RUNNER]) {
        let mut tx = session_as(db, role).await;
        let error =
            sqlx::query("SELECT public.lifecycle_fence_effects(gen_random_uuid(),'system')")
                .execute(&mut *tx)
                .await
                .expect_err("helper");
        assert_eq!(lifecycle::failure(error).0, PERMISSION_DENIED, "{role}");
    }
}

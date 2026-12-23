//! 4-04 S4: the new `lifecycle_schedule` body — the system auto-deletion
//! recheck (ADR-0004 p. 2a, D-12) and the subscription cancel the deletion
//! itself sets (ADR-0007 p. 6, D-9).

use crate::fixture::Database;
use crate::lifecycle::{
    INSUFFICIENT_PRIVILEGE, INVALID_STATE, NOT_DUE, Org, Subscription, due, flag, jobs,
    organization, outbox, request, schedule, subscribe, unpaid,
};
use sqlx::PgPool;

async fn system_schedule(db: &PgPool, org: Org) -> Result<uuid::Uuid, (String, String)> {
    schedule(db, ("organization", org.id), None).await
}

async fn assert_not_due(db: &PgPool, org: Org, case: &str) {
    assert_eq!(
        system_schedule(db, org).await,
        Err((INVALID_STATE.into(), NOT_DUE.into())),
        "{case}"
    );
    assert_eq!(jobs(db, org).await, 0, "{case}: a refusal leaves no job");
}

/// An organization due by every rule except the one `setup` breaks.
async fn refused_case(db: &PgPool, case: &str, setup: impl AsyncFnOnce(Org)) {
    let org = organization(db).await;
    due(db, org).await;
    setup(org).await;
    assert_not_due(db, org, case).await;
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn autodelete_system_schedule_rechecks() {
    let database = Database::new().await;
    let db = &database.admin;

    refused_case(db, "active subscription", async |org| {
        subscribe(db, org, Subscription::Active).await;
    })
    .await;
    refused_case(
        db,
        "cancel_at_period_end before the period end",
        async |org| {
            subscribe(db, org, Subscription::ActiveCancelling).await;
        },
    )
    .await;
    refused_case(db, "past_due within 14 days", async |org| {
        subscribe(db, org, Subscription::PastDue { days: 3 }).await;
    })
    .await;
    refused_case(db, "day-60 letter 29 days ago", async |org| {
        unpaid(db, org, Some(100), None, Some(29)).await;
    })
    .await;
    refused_case(db, "no day-60 letter", async |org| {
        unpaid(db, org, Some(100), None, None).await;
    })
    .await;
    refused_case(db, "letter of an earlier cycle", async |org| {
        // Kept 95 days ago: a new cycle, the letter predates it.
        unpaid(db, org, Some(200), Some(95), Some(150)).await;
    })
    .await;
    refused_case(db, "89 days from the base", async |org| {
        unpaid(db, org, Some(89), None, Some(31)).await;
    })
    .await;
    refused_case(db, "kept data restarts the count", async |org| {
        unpaid(db, org, Some(200), Some(60), Some(35)).await;
    })
    .await;
    refused_case(db, "never unpaid", async |org| {
        unpaid(db, org, None, None, Some(40)).await;
    })
    .await;
    refused_case(db, "pending checkout", async |org| {
        sqlx::query(
            "INSERT INTO public.checkout (organization_id,plan_id,provider,url,expires_at) \
             VALUES ($1,'paid_1m','fake','http://127.0.0.1:1/checkout/cs',now() + interval '1 hour')",
        )
        .bind(org.id)
        .execute(db)
        .await
        .expect("pending checkout");
    })
    .await;
    refused_case(db, "internal organization", async |org| {
        sqlx::query(
            "INSERT INTO public.plan_version (organization_id,version,effective_from,limits_effective_at,plan_id) \
             VALUES ($1,1,date_trunc('hour',now()) - interval '1 day',date_trunc('hour',now()) - interval '1 day','internal')",
        )
        .bind(org.id)
        .execute(db)
        .await
        .expect("internal version");
    })
    .await;
    refused_case(db, "trial running", async |org| {
        sqlx::query("UPDATE public.organization SET trial_started_at=date_trunc('hour',now()) - interval '1 day' WHERE id=$1")
            .bind(org.id)
            .execute(db)
            .await
            .expect("trial");
    })
    .await;

    // The system never deletes a project.
    let org = organization(db).await;
    due(db, org).await;
    let project: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO public.project (organization_id,name,timezone) VALUES ($1,'Site','UTC') RETURNING id",
    )
    .bind(org.id)
    .fetch_one(db)
    .await
    .expect("project");
    let refused = schedule(db, ("project", project), None).await;
    assert_eq!(
        refused.map_err(|(code, _)| code),
        Err(INSUFFICIENT_PRIVILEGE.into())
    );

    // Due: scheduled by `system`, with the auto-deletion audit row.
    let job = system_schedule(db, org).await.expect("due organization");
    let (requested_by, action): (Option<uuid::Uuid>, String) = sqlx::query_as(
        "SELECT j.requested_by,a.action FROM public.deletion_job j \
         JOIN public.audit_event a ON a.target_id=j.id WHERE j.id=$1",
    )
    .bind(job)
    .fetch_one(db)
    .await
    .expect("job and audit");
    assert_eq!(
        (requested_by, action.as_str()),
        (None, "organization.auto_deletion_scheduled")
    );

    // Past the paid window: a lapsed past_due or a canceled subscription is due.
    for (subscription, cancels) in [
        (Subscription::PastDue { days: 20 }, true),
        (Subscription::Canceled, false),
    ] {
        let org = organization(db).await;
        due(db, org).await;
        subscribe(db, org, subscription).await;
        let job = system_schedule(db, org)
            .await
            .expect("unpaid with a lapsed subscription");
        assert_eq!(flag(db, job).await, cancels);
        assert_eq!(outbox(db, org).await.len(), usize::from(cancels));
    }
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn deletion_request_flags_only_live_uncancelled_subscription() {
    let database = Database::new().await;
    let db = &database.admin;

    let org = organization(db).await;
    subscribe(db, org, Subscription::Active).await;
    let job = request(db, org).await;
    assert!(
        flag(db, job).await,
        "a live renewing subscription is cancelled by the deletion"
    );
    assert_eq!(
        outbox(db, org).await,
        [(
            Some(job),
            "cancel_at_period_end".to_owned(),
            "fake".to_owned(),
            format!("sub_{}", org.id.simple()),
            "pending".to_owned(),
        )]
    );

    // The owner cancelled renewal before: nothing to resume later.
    for (case, subscription) in [
        (
            "owner already cancelled",
            Some(Subscription::ActiveCancelling),
        ),
        ("canceled", Some(Subscription::Canceled)),
        ("pending", Some(Subscription::Pending)),
        ("no subscription", None),
    ] {
        let org = organization(db).await;
        if let Some(subscription) = subscription {
            subscribe(db, org, subscription).await;
        }
        let job = request(db, org).await;
        assert!(!flag(db, job).await, "{case}: no flag");
        assert!(outbox(db, org).await.is_empty(), "{case}: no provider call");
    }

    // A project deletion never touches the organization's subscription.
    let org = organization(db).await;
    subscribe(db, org, Subscription::Active).await;
    let project: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO public.project (organization_id,name,timezone) VALUES ($1,'Site','UTC') RETURNING id",
    )
    .bind(org.id)
    .fetch_one(db)
    .await
    .expect("project");
    let job = schedule(db, ("project", project), Some(org.owner))
        .await
        .expect("project deletion");
    assert!(!flag(db, job).await);
    assert!(outbox(db, org).await.is_empty());
}

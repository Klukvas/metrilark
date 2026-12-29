//! `metrilark org set-plan` against a live migrated control plane
//! (`scripts/ci.sh --only integration`) under the real `cp_operator_cli` login.
#![allow(clippy::expect_used, clippy::unwrap_used)]

#[path = "../../storage/tests/billing_schema_live/fixture.rs"]
mod fixture;

use chrono::{DateTime, TimeDelta, Utc};
use fixture::Database;
use metrilark_ops::org_plan::{SetPlanError, SetPlanOutcome, set_internal};
use metrilark_ops::probe_org::{ProbeError, internal_create};
use serde_json::{Value, json};
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use uuid::Uuid;

const REASON: &str = "own organization of the service owner";

async fn operator(db: &PgPool) -> PgPool {
    let variable = |key| std::env::var(format!("METRILARK__CONTROL_DB__{key}")).ok();
    fixture::set_login_password("cp_operator_cli").await;
    let database: String = sqlx::query_scalar("SELECT current_database()::text")
        .fetch_one(db)
        .await
        .unwrap();
    let options = PgConnectOptions::new()
        .host(&variable("HOST").unwrap_or_else(|| "127.0.0.1".into()))
        .port(variable("PORT").map_or(5432, |port| port.parse().unwrap()))
        .username("cp_operator_cli")
        .password(&variable("PASSWORD").expect("test database password"))
        .database(&database);
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect_with(options)
        .await
        .unwrap();
    let login: String = sqlx::query_scalar("SELECT session_user::text")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(login, "cp_operator_cli");
    pool
}

/// An organization as sign-up leaves it: an owner and a trial not started yet.
async fn signed_up(db: &PgPool) -> (Uuid, Uuid) {
    // The owner check is deferred: organization and owner commit together.
    let mut tx = db.begin().await.unwrap();
    let user: Uuid = sqlx::query_scalar(
        "INSERT INTO public.user (email,email_canonical) VALUES ($1,$1) RETURNING id",
    )
    .bind(format!("plan-{}@example.test", Uuid::new_v4().simple()))
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    let organization: Uuid = sqlx::query_scalar(
        "INSERT INTO public.organization (name,created_by,trial_eligible) VALUES ('Plan',$1,true) RETURNING id",
    )
    .bind(user)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO public.membership (organization_id,user_id,role) VALUES ($1,$2,'owner')",
    )
    .bind(organization)
    .bind(user)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    (organization, user)
}

/// The same organization after its first project: the trigger writes version 1.
async fn on_trial(db: &PgPool) -> (Uuid, Uuid) {
    let (organization, user) = signed_up(db).await;
    sqlx::query("UPDATE public.organization SET trial_started_at=date_trunc('hour',now(),'UTC')-interval '40 days' WHERE id=$1")
        .bind(organization)
        .execute(db)
        .await
        .unwrap();
    (organization, user)
}

async fn versions(db: &PgPool, organization: Uuid) -> Vec<(i32, String)> {
    sqlx::query_as(
        "SELECT version,plan_id FROM public.plan_version WHERE organization_id=$1 ORDER BY version",
    )
    .bind(organization)
    .fetch_all(db)
    .await
    .unwrap()
}

async fn journal_rows(db: &PgPool) -> i64 {
    sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM public.operator_event)+(SELECT count(*) FROM public.audit_event)",
    )
    .fetch_one(db)
    .await
    .unwrap()
}

async fn billing_state(db: &PgPool, organization: Uuid) -> String {
    sqlx::query_scalar(
        "SELECT billing_state FROM public.organization_billing_state WHERE organization_id=$1",
    )
    .bind(organization)
    .fetch_one(db)
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL control plane"]
async fn set_plan_moves_a_trial_organization_once_and_audits_it() {
    let database = Database::new().await;
    let db = &database.admin;
    let operator = operator(db).await;
    let (organization, _) = on_trial(db).await;

    let before = Utc::now();
    let outcome = set_internal(&operator, organization, REASON).await.unwrap();
    let SetPlanOutcome::Changed {
        previous,
        version,
        effective_from,
    } = outcome
    else {
        unreachable!("the first run changes the plan");
    };
    assert_eq!((previous.as_str(), version), ("trial", 2));
    assert!(effective_from > before && effective_from <= Utc::now() + TimeDelta::minutes(61));
    let stored: (DateTime<Utc>, DateTime<Utc>, bool) = sqlx::query_as(
        "SELECT effective_from,limits_effective_at,included_events IS NULL AND stop_point_pct IS NULL
         AND trusted_stop_pct IS NULL AND tolerance IS NULL AND staging_limit IS NULL
         FROM public.plan_version WHERE organization_id=$1 AND version=2",
    )
    .bind(organization)
    .fetch_one(db)
    .await
    .unwrap();
    assert_eq!(stored, (effective_from, effective_from, true));

    let journal: (String, String, Option<Uuid>, Value) = sqlx::query_as(
        "SELECT actor_kind,target_type,target_id,details FROM public.operator_event WHERE action='org.set_plan'",
    )
    .fetch_one(db)
    .await
    .unwrap();
    assert_eq!(
        journal,
        (
            "operator".into(),
            "organization".into(),
            Some(organization),
            json!({"from_plan_id":"trial","to_plan_id":"internal","version":2,"reason":REASON}),
        )
    );
    // The owner reads this row: exactly the two fields of the contract.
    let audit: (String, String, Option<Uuid>, Value) = sqlx::query_as(
        "SELECT actor_kind,target_type,target_id,details FROM public.audit_event
         WHERE organization_id=$1 AND action='subscription.plan_changed'",
    )
    .bind(organization)
    .fetch_one(db)
    .await
    .unwrap();
    assert_eq!(
        audit,
        (
            "operator".into(),
            "organization".into(),
            Some(organization),
            json!({"from_plan_id":"trial","to_plan_id":"internal"}),
        )
    );

    let again = set_internal(&operator, organization, REASON).await.unwrap();
    assert_eq!(again, SetPlanOutcome::AlreadyInternal);
    assert_eq!(versions(db, organization).await.len(), 2);
    assert_eq!(journal_rows(db).await, 2);

    // The expired trial stays closed until the hour, then every reader of the
    // plan sees `internal`: open ingestion, no quota, no end.
    assert_eq!(billing_state(db, organization).await, "none");
    sqlx::query(
        "UPDATE public.plan_version SET effective_from=date_trunc('hour',now(),'UTC'),
         limits_effective_at=date_trunc('hour',now(),'UTC') WHERE organization_id=$1 AND version=2",
    )
    .bind(organization)
    .execute(db)
    .await
    .unwrap();
    assert_eq!(billing_state(db, organization).await, "internal");
    let open: bool = sqlx::query_scalar(
        "SELECT plan_kind='internal' AND included_events IS NULL AND ingest_allowed_from<=now()
         AND ingest_stops_at IS NULL AND window_start IS NOT NULL
         FROM public.organization_plan_view WHERE organization_id=$1 AND version=2",
    )
    .bind(organization)
    .fetch_one(db)
    .await
    .unwrap();
    assert!(open);
    operator.close().await;
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL control plane"]
async fn set_plan_refusals_write_nothing() {
    let database = Database::new().await;
    let db = &database.admin;
    let operator = operator(db).await;
    let refused = async |organization, expected: SetPlanError| {
        assert_eq!(
            set_internal(&operator, organization, REASON).await,
            Err(expected)
        );
    };
    refused(Uuid::new_v4(), SetPlanError::OrganizationNotFound).await;
    let (without_plan, _) = signed_up(db).await;
    refused(without_plan, SetPlanError::NoPlan).await;

    let (organization, _) = on_trial(db).await;
    assert_eq!(
        set_internal(&operator, organization, " ").await,
        Err(SetPlanError::InvalidInput)
    );
    for state in ["deleting.scheduled", "deleting.fenced", "deleted"] {
        let mut tx = db.begin().await.unwrap();
        // Only the state matters here, not the columns the lifecycle keeps with it.
        sqlx::query("SET LOCAL session_replication_role=replica")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE public.organization SET lifecycle_state=$2,deletion_requested_at=now(),fenced_at=now(),deleted_at=now() WHERE id=$1",
        )
        .bind(organization)
        .bind(state)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        refused(organization, SetPlanError::OrganizationNotActive).await;
    }

    let (paying, _) = on_trial(db).await;
    sqlx::query(
        "INSERT INTO public.plan_version
         (organization_id,version,effective_from,limits_effective_at,plan_id,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit)
         SELECT $1,2,date_trunc('hour',now(),'UTC'),now(),id,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit
         FROM public.plan WHERE id='paid_1m'",
    )
    .bind(paying)
    .execute(db)
    .await
    .unwrap();
    refused(paying, SetPlanError::PaidPlan).await;

    // The organization's audit is the last insert: its refusal rolls back all.
    let (audited, _) = on_trial(db).await;
    sqlx::query("REVOKE INSERT (details) ON public.audit_event FROM cp_operator_cli")
        .execute(db)
        .await
        .unwrap();
    refused(audited, SetPlanError::Db("db_permission_denied")).await;
    assert_eq!(versions(db, audited).await, [(1, "trial".to_owned())]);
    assert_eq!(journal_rows(db).await, 0);
    operator.close().await;
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL control plane"]
async fn the_probe_is_created_and_read_next_to_an_organization_moved_to_internal() {
    let database = Database::new().await;
    let db = &database.admin;
    let operator = operator(db).await;
    let (organization, owner) = on_trial(db).await;
    set_internal(&operator, organization, REASON).await.unwrap();

    let probe = internal_create(&operator, owner).await.unwrap();
    assert_ne!(probe.organization, organization);
    assert_eq!(internal_create(&operator, owner).await.unwrap(), probe);
    // The probe itself is already internal.
    assert_eq!(
        set_internal(&operator, probe.organization, REASON).await,
        Ok(SetPlanOutcome::AlreadyInternal)
    );

    // An organization created as internal is still a second probe.
    let (created_internal, _) = signed_up(db).await;
    sqlx::query(
        "INSERT INTO public.plan_version (organization_id,version,effective_from,limits_effective_at,plan_id)
         VALUES ($1,1,date_trunc('hour',now(),'UTC'),date_trunc('hour',now(),'UTC'),'internal')",
    )
    .bind(created_internal)
    .execute(db)
    .await
    .unwrap();
    assert!(matches!(
        internal_create(&operator, owner).await,
        Err(ProbeError::Conflict)
    ));
    operator.close().await;
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL control plane"]
async fn two_operators_write_one_version() {
    let database = Database::new().await;
    let db = &database.admin;
    let operator = operator(db).await;
    let (organization, _) = on_trial(db).await;
    let results = tokio::join!(
        set_internal(&operator, organization, REASON),
        set_internal(&operator, organization, REASON)
    );
    let changed = [&results.0, &results.1]
        .into_iter()
        .filter(|result| matches!(result, Ok(SetPlanOutcome::Changed { .. })))
        .count();
    assert_eq!(changed, 1, "{results:?}");
    for result in [&results.0, &results.1] {
        assert!(
            matches!(result, Ok(_) | Err(SetPlanError::Concurrent)),
            "{result:?}"
        );
    }
    assert_eq!(versions(db, organization).await.len(), 2);
    assert_eq!(journal_rows(db).await, 2);
    operator.close().await;
}

//! S13 on a disposable migrated CP. The producer and ingestion projection
//! use separate authenticated sessions with their actual column grants.
#![allow(clippy::expect_used, clippy::unwrap_used)]

#[path = "../../storage/tests/billing_schema_live/fixture.rs"]
mod fixture;

use fixture::Database;
use metrilark_control::public_id;
use metrilark_ops::probe_org::{ProbeError, internal_create};
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use uuid::Uuid;

async fn login(db: &PgPool, role: &'static str) -> PgPool {
    let variable = |key| std::env::var(format!("METRILARK__CONTROL_DB__{key}")).ok();
    let password = variable("PASSWORD").expect("test database password");
    assert!(matches!(role, "cp_operator_cli" | "cp_ingest"));
    fixture::set_login_password(role).await;
    let name: String = sqlx::query_scalar("SELECT current_database()::text")
        .fetch_one(db)
        .await
        .unwrap();
    let options = PgConnectOptions::new()
        .host(&variable("HOST").unwrap_or_else(|| "127.0.0.1".into()))
        .port(variable("PORT").map_or(5432, |port| port.parse().unwrap()))
        .username(role)
        .password(&password)
        .database(&name);
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect_with(options)
        .await
        .unwrap();
    let actual: String = sqlx::query_scalar("SELECT session_user::text")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(actual, role);
    pool
}

async fn user(db: &PgPool) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO public.user (email,email_canonical) VALUES ($1,$1) RETURNING id",
    )
    .bind(format!("probe-{}@example.test", Uuid::new_v4()))
    .fetch_one(db)
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL control plane"]
async fn probe_org_create_internal_plan_idempotent() {
    let database = Database::new().await;
    let db = &database.admin;
    let operator = login(db, "cp_operator_cli").await;
    let ingest = login(db, "cp_ingest").await;
    let owner = user(db).await;
    let other = user(db).await;
    let columns: Vec<(String, String)> = sqlx::query_as(
        "SELECT privilege_type::text,column_name::text FROM information_schema.role_column_grants
         WHERE table_schema='public' AND table_name='project_settings' AND grantee='cp_operator_cli'",
    ).fetch_all(db).await.unwrap();
    assert_eq!(columns, [("INSERT".into(), "project_id".into())]);
    assert!(matches!(
        internal_create(&operator, Uuid::new_v4()).await,
        Err(ProbeError::OwnerNotActive)
    ));

    // The audit is the last insert. A refusal must roll back even the plan.
    sqlx::query("REVOKE INSERT (details) ON public.operator_event FROM cp_operator_cli")
        .execute(db)
        .await
        .unwrap();
    assert!(matches!(
        internal_create(&operator, owner).await,
        Err(ProbeError::Database)
    ));
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM public.organization")
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(count, 0);
    sqlx::query("GRANT INSERT (details) ON public.operator_event TO cp_operator_cli")
        .execute(db)
        .await
        .unwrap();

    let (a, b) = tokio::join!(
        internal_create(&operator, owner),
        internal_create(&operator, owner)
    );
    let probe = a.unwrap();
    assert!(probe == b.unwrap());
    assert!(probe == internal_create(&operator, owner).await.unwrap());
    assert!(matches!(
        internal_create(&operator, other).await,
        Err(ProbeError::Conflict)
    ));
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM public.organization")
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(count, 1);
    let organization: Uuid = sqlx::query_scalar(
        "SELECT o.id FROM public.organization o JOIN public.membership m ON o.id=m.organization_id
         WHERE o.created_by=$1 AND m.user_id=$1 AND m.role='owner' AND NOT o.trial_eligible
         AND o.trial_started_at IS NULL AND o.unpaid_since IS NULL",
    )
    .bind(owner)
    .fetch_one(db)
    .await
    .unwrap();
    assert_eq!(organization, probe.organization);
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.operator_event WHERE action='org.internal_create'
         AND target_id=$1 AND details->>'owner'=$2",
    )
    .bind(organization)
    .bind(owner.to_string())
    .fetch_one(db)
    .await
    .unwrap();
    assert_eq!(count, 1);
    let plan: String = sqlx::query_scalar(
        "SELECT plan_kind FROM public.organization_plan_view WHERE organization_id=$1
         AND included_events IS NULL AND stop_point_pct IS NULL AND trusted_stop_pct IS NULL
         AND staging_limit IS NULL AND tolerance IS NULL AND ingest_allowed_from<=now() AND ingest_stops_at IS NULL",
    ).bind(organization).fetch_one(&ingest).await.unwrap();
    assert_eq!(plan, "internal");
    let project: Uuid = sqlx::query_scalar(
        "SELECT project_id FROM public.ingest_project WHERE organization_id=$1
         AND lifecycle_state='active' AND config_version=1 AND property_policy='open'",
    )
    .bind(organization)
    .fetch_one(&ingest)
    .await
    .unwrap();
    assert_eq!(project, probe.project);
    let date_matches: bool = sqlx::query_scalar(
        "SELECT timezone='UTC' AND first_analytic_date=(created_at AT TIME ZONE 'UTC')::date
         FROM public.project WHERE id=$1",
    )
    .bind(project)
    .fetch_one(db)
    .await
    .unwrap();
    assert!(date_matches);
    let initial = environments(&ingest, project).await;
    assert_eq!(initial.len(), 2);
    for ((id, kind, value), (expected, prefix)) in initial
        .iter()
        .zip([("production", "mlk_prod_pk_"), ("staging", "mlk_stg_pk_")])
    {
        assert_eq!(kind, expected);
        assert!(value.starts_with(prefix));
        assert_eq!(public_id::normalize(value).as_ref(), Some(value));
        if expected == "production" {
            assert_eq!(probe.environment, *id);
            assert_eq!(probe.public_id, *value);
        }
        // A retry must not silently issue a replacement for a disabled key.
        sqlx::query(
            "UPDATE public.public_identifier SET suspended_at=now() WHERE environment_id=$1",
        )
        .bind(id)
        .execute(db)
        .await
        .unwrap();
        assert!(matches!(
            internal_create(&operator, owner).await,
            Err(ProbeError::Conflict)
        ));
        sqlx::query(
            "UPDATE public.public_identifier SET suspended_at=NULL WHERE environment_id=$1",
        )
        .bind(id)
        .execute(db)
        .await
        .unwrap();
        sqlx::query("UPDATE public.environment SET hostname_filter_enabled=true WHERE id=$1")
            .bind(id)
            .execute(db)
            .await
            .unwrap();
        assert!(matches!(
            internal_create(&operator, owner).await,
            Err(ProbeError::Conflict)
        ));
        sqlx::query("UPDATE public.environment SET hostname_filter_enabled=false WHERE id=$1")
            .bind(id)
            .execute(db)
            .await
            .unwrap();
    }
    assert_eq!(probe, internal_create(&operator, owner).await.unwrap());
    assert_eq!(initial, environments(&ingest, project).await);
    assert!(!format!("{probe:?}").contains(&probe.public_id));
    reject_quota_changes(db, &operator, owner, organization).await;
    assert_eq!(probe, internal_create(&operator, owner).await.unwrap());
    assert_eq!(initial, environments(&ingest, project).await);
    // A partially provisioned project is a conflict, not a request to repair it.
    let staging = initial[1].0;
    sqlx::query("DELETE FROM public.public_identifier WHERE environment_id=$1")
        .bind(staging)
        .execute(db)
        .await
        .unwrap();
    sqlx::query("DELETE FROM public.environment WHERE id=$1")
        .bind(staging)
        .execute(db)
        .await
        .unwrap();
    assert!(matches!(
        internal_create(&operator, owner).await,
        Err(ProbeError::Conflict)
    ));
    assert_eq!(environments(&ingest, project).await, initial[..1]);
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.operator_event WHERE action='org.internal_create'",
    )
    .fetch_one(db)
    .await
    .unwrap();
    assert_eq!(count, 1);
    operator.close().await;
    ingest.close().await;
}

async fn environments(ingest: &PgPool, project: Uuid) -> Vec<(Uuid, String, String)> {
    sqlx::query_as(
        "SELECT e.id,e.kind,i.value FROM public.ingest_environment e JOIN public.public_identifier i ON i.environment_id=e.id
         WHERE e.project_id=$1 AND NOT e.hostname_filter_enabled ORDER BY e.kind",
    ).bind(project).fetch_all(ingest).await.unwrap()
}

async fn reject_quota_changes(db: &PgPool, operator: &PgPool, owner: Uuid, organization: Uuid) {
    // An effective change and a scheduled one both invalidate the probe.
    for hours in [0_i32, 24] {
        sqlx::query(
            "INSERT INTO public.plan_version
             (organization_id,version,effective_from,limits_effective_at,plan_id,included_events,stop_point_pct,tolerance,staging_limit)
             SELECT $1,2,date_trunc('hour',now())+make_interval(hours=>$2),date_trunc('hour',now())+make_interval(hours=>$2),
             id,included_events,stop_point_pct,tolerance,staging_limit FROM public.plan WHERE id='trial'",
        ).bind(organization).bind(hours).execute(db).await.unwrap();
        assert!(matches!(
            internal_create(operator, owner).await,
            Err(ProbeError::Conflict)
        ));
        let removed = sqlx::query("DELETE FROM public.plan_version WHERE organization_id=$1 AND version=2 AND plan_id='trial'")
            .bind(organization).execute(db).await.unwrap();
        assert_eq!(removed.rows_affected(), 1);
    }
}

//! 4-08 S12: `metrilark ingest pause|resume` against a live migrated control
//! plane (`scripts/ci.sh --only integration`) under the real
//! `cp_operator_cli` login: one transaction for the change and both audit
//! rows, and a resume that clears only the three pause columns.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

#[path = "../../storage/tests/billing_schema_live/fixture.rs"]
mod fixture;

use fixture::Database;
use metrilark_ops::ingest_pause::{
    IngestPauseCommand, IngestPauseError, IngestPauseReason, set_ingest_pause,
};
use serde_json::json;
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use uuid::Uuid;

fn variable(key: &str) -> Option<String> {
    std::env::var(format!("METRILARK__CONTROL_DB__{key}")).ok()
}

/// The fixture's roles are its own: `cp_operator_cli` gets the superuser's
/// password for the test and logs in for real, so `session_user` is checked.
async fn operator(db: &PgPool) -> PgPool {
    let password = variable("PASSWORD").expect("METRILARK__CONTROL_DB__PASSWORD");
    fixture::set_login_password("cp_operator_cli").await;
    let database: String = sqlx::query_scalar("SELECT current_database()::text")
        .fetch_one(db)
        .await
        .expect("database");
    let options = PgConnectOptions::new()
        .host(&variable("HOST").unwrap_or_else(|| "127.0.0.1".to_owned()))
        .port(variable("PORT").map_or(5432, |port| port.parse().expect("port")))
        .username("cp_operator_cli")
        .password(&password)
        .database(&database);
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .expect("cp_operator_cli pool");
    let login: String = sqlx::query_scalar("SELECT session_user::text")
        .fetch_one(&pool)
        .await
        .expect("session user");
    assert_eq!(login, "cp_operator_cli");
    pool
}

struct Seed {
    organization: Uuid,
    project: Uuid,
    environment: Uuid,
}

/// An organization with one project and environment, a suspended backend
/// key and public identifier, and an unconfirmed project hold.
async fn seed(db: &PgPool) -> Seed {
    // The owner check is deferred: organization and owner commit together.
    let mut tx = db.begin().await.expect("seed tx");
    let user: Uuid = sqlx::query_scalar(
        "INSERT INTO public.user (email,email_canonical,name) VALUES ($1,$1,'Pause') RETURNING id",
    )
    .bind(format!("pause-{}@example.test", Uuid::new_v4().simple()))
    .fetch_one(&mut *tx)
    .await
    .expect("user");
    let organization: Uuid = sqlx::query_scalar(
        "INSERT INTO public.organization (name,created_by,trial_eligible) VALUES ('Pause',$1,false) RETURNING id",
    )
    .bind(user)
    .fetch_one(&mut *tx)
    .await
    .expect("organization");
    sqlx::query(
        "INSERT INTO public.membership (organization_id,user_id,role) VALUES ($1,$2,'owner')",
    )
    .bind(organization)
    .bind(user)
    .execute(&mut *tx)
    .await
    .expect("owner");
    tx.commit().await.expect("seed commit");
    let project: Uuid = sqlx::query_scalar(
        "INSERT INTO public.project (organization_id,name,timezone) VALUES ($1,'Pause','UTC') RETURNING id",
    )
    .bind(organization)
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
    for sql in [
        "INSERT INTO public.backend_key (environment_id,prefix,secret_hash,display_suffix,suspended_at) \
         VALUES ($1,'mlk_prod_sk_',public.gen_random_bytes(32),'abcd',now() - interval '1 hour')",
        "INSERT INTO public.public_identifier (environment_id,value,suspended_at) \
         VALUES ($1,'mlk_prod_pk_' || left(md5(gen_random_uuid()::text) || md5(gen_random_uuid()::text),33),now() - interval '1 hour')",
    ] {
        sqlx::query(sql)
            .bind(environment)
            .execute(db)
            .await
            .expect(sql);
    }
    sqlx::query(
        "INSERT INTO public.registry_hold (registry_seq,kind,organization_id,project_id) \
         VALUES (nextval('public.deletion_registry_seq'),'project',$1,$2)",
    )
    .bind(organization)
    .bind(project)
    .execute(db)
    .await
    .expect("hold");
    Seed {
        organization,
        project,
        environment,
    }
}

/// Everything a resume must leave alone: holds, deletion state and
/// `suspended_at` of the environment's keys and identifiers.
async fn untouched(db: &PgPool, seed: &Seed) -> String {
    sqlx::query_scalar(
        "SELECT concat_ws('|', \
           (SELECT string_agg(concat_ws(',',registry_seq,kind,held_at,confirmed_at,voided_at),';' ORDER BY registry_seq) \
              FROM public.registry_hold WHERE project_id=$1), \
           (SELECT count(*) FROM public.deletion_registry WHERE project_id=$1 OR organization_id=$2), \
           (SELECT concat_ws(',',lifecycle_state,generation,deletion_requested_at,fenced_at) FROM public.project WHERE id=$1), \
           (SELECT concat_ws(',',lifecycle_state,deletion_requested_at,fenced_at) FROM public.organization WHERE id=$2), \
           (SELECT string_agg(concat_ws(',',suspended_at,revoked_at),';' ORDER BY id) FROM public.backend_key WHERE environment_id=$3), \
           (SELECT string_agg(concat_ws(',',suspended_at,revoked_at),';' ORDER BY id) FROM public.public_identifier WHERE environment_id=$3))",
    )
    .bind(seed.project)
    .bind(seed.organization)
    .bind(seed.environment)
    .fetch_one(db)
    .await
    .expect("untouched state")
}

/// `(ingest_paused_at set, reason, paused_by)` and the view ingestion reads.
async fn pause_state(db: &PgPool, environment: Uuid) -> (bool, Option<String>, Option<Uuid>, bool) {
    let (paused, reason, by): (bool, Option<String>, Option<Uuid>) = sqlx::query_as(
        "SELECT ingest_paused_at IS NOT NULL,ingest_pause_reason,paused_by FROM public.environment WHERE id=$1",
    )
    .bind(environment)
    .fetch_one(db)
    .await
    .expect("pause state");
    let seen: bool = sqlx::query_scalar(
        "SELECT ingest_paused_at IS NOT NULL FROM public.ingest_environment WHERE id=$1",
    )
    .bind(environment)
    .fetch_one(db)
    .await
    .expect("ingest view");
    (paused, reason, by, seen)
}

/// `(id, action, details)` of the operator journal and `(action, details)` of
/// the organization's audit for this environment, oldest first.
async fn journals(
    db: &PgPool,
    seed: &Seed,
) -> (
    Vec<(Uuid, String, serde_json::Value)>,
    Vec<(String, serde_json::Value)>,
) {
    let operator = sqlx::query_as(
        "SELECT id,action,details FROM public.operator_event \
         WHERE target_type='environment' AND target_id=$1 AND actor_kind='operator' ORDER BY at,id",
    )
    .bind(seed.environment)
    .fetch_all(db)
    .await
    .expect("operator events");
    let audit = sqlx::query_as(
        "SELECT action,details FROM public.audit_event \
         WHERE organization_id=$1 AND target_type='environment' AND target_id=$2 AND actor_kind='operator' ORDER BY at,id",
    )
    .bind(seed.organization)
    .bind(seed.environment)
    .fetch_all(db)
    .await
    .expect("audit events");
    (operator, audit)
}

fn details(seed: &Seed, before: bool, after: bool) -> serde_json::Value {
    json!({
        "environment_id": seed.environment.to_string(),
        "reason": "abuse",
        "paused_before": before,
        "paused_after": after,
    })
}

/// A failing audit insert: the change and the operator row go with it.
async fn refuse_audit(db: &PgPool, refuse: bool) {
    let sql = if refuse {
        "CREATE FUNCTION public.test_refuse_audit() RETURNS trigger LANGUAGE plpgsql AS \
         $$BEGIN RAISE EXCEPTION 'audit refused'; END$$; \
         CREATE TRIGGER test_refuse_audit BEFORE INSERT ON public.audit_event \
         FOR EACH ROW EXECUTE FUNCTION public.test_refuse_audit();"
    } else {
        "DROP TRIGGER test_refuse_audit ON public.audit_event; DROP FUNCTION public.test_refuse_audit();"
    };
    sqlx::raw_sql(sql).execute(db).await.expect("audit trigger");
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn ingest_pause_resume_audit_rollback() {
    let database = Database::new().await;
    let db = &database.admin;
    let operator = operator(db).await;
    let seed = seed(db).await;
    let before = untouched(db, &seed).await;
    let call = |command| {
        set_ingest_pause(
            &operator,
            command,
            seed.environment,
            IngestPauseReason::Abuse,
        )
    };

    refuse_audit(db, true).await;
    let refused = call(IngestPauseCommand::Pause).await;
    refuse_audit(db, false).await;
    assert!(
        matches!(refused, Err(IngestPauseError::Db(_))),
        "{refused:?}"
    );
    assert_eq!(
        pause_state(db, seed.environment).await,
        (false, None, None, false)
    );
    assert_eq!(
        journals(db, &seed).await,
        (vec![], vec![]),
        "a failed audit leaves no trace"
    );

    assert_eq!(call(IngestPauseCommand::Pause).await, Ok(true));
    let (operator_rows, audit_rows) = journals(db, &seed).await;
    let (event, action, paused) = operator_rows[0].clone();
    assert_eq!(
        (action.as_str(), &paused),
        ("ingest.pause", &details(&seed, false, true))
    );
    assert_eq!(
        audit_rows,
        vec![(
            "operator.ingest.pause".to_owned(),
            details(&seed, false, true)
        )]
    );
    assert_eq!(
        pause_state(db, seed.environment).await,
        (true, Some("abuse".to_owned()), Some(event), true),
        "paused_by is the pause's own operator_event row"
    );

    assert_eq!(
        call(IngestPauseCommand::Pause).await,
        Ok(false),
        "a repeat changes nothing"
    );
    assert_eq!(pause_state(db, seed.environment).await.2, Some(event));

    refuse_audit(db, true).await;
    let refused = call(IngestPauseCommand::Resume).await;
    refuse_audit(db, false).await;
    assert!(
        matches!(refused, Err(IngestPauseError::Db(_))),
        "{refused:?}"
    );
    assert_eq!(
        pause_state(db, seed.environment).await,
        (true, Some("abuse".to_owned()), Some(event), true),
        "a failed audit keeps the pause"
    );

    assert_eq!(call(IngestPauseCommand::Resume).await, Ok(true));
    assert_eq!(
        pause_state(db, seed.environment).await,
        (false, None, None, false)
    );
    assert_eq!(call(IngestPauseCommand::Resume).await, Ok(false));
    assert_eq!(
        untouched(db, &seed).await,
        before,
        "resume leaves deletion, restore hold and suspended_at alone"
    );

    let (operator_rows, audit_rows) = journals(db, &seed).await;
    let expected = [
        ("ingest.pause", false, true),
        ("ingest.pause", true, true),
        ("ingest.resume", true, false),
        ("ingest.resume", false, false),
    ];
    assert_eq!(operator_rows.len(), expected.len());
    for ((_, action, value), (want, before, after)) in operator_rows.iter().zip(expected) {
        assert_eq!(
            (action.as_str(), value),
            (want, &details(&seed, before, after))
        );
    }
    let audit_actions: Vec<_> = audit_rows
        .iter()
        .map(|(action, _)| action.as_str())
        .collect();
    assert_eq!(
        audit_actions,
        [
            "operator.ingest.pause",
            "operator.ingest.pause",
            "operator.ingest.resume",
            "operator.ingest.resume"
        ]
    );

    let missing = set_ingest_pause(
        &operator,
        IngestPauseCommand::Pause,
        Uuid::new_v4(),
        IngestPauseReason::Incident,
    )
    .await;
    assert_eq!(missing, Err(IngestPauseError::EnvironmentNotFound));
    assert_eq!(journals(db, &seed).await.0.len(), expected.len());
    operator.close().await;
}

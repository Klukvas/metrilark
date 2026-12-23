//! 3-06 S6: night cleanup boundaries for outcome / sdk_seen (never reads token_hash).
#![cfg(feature = "test-hooks")]
use chrono::{Duration, DurationRound, Utc};
use metrilark_control::{
    authz::{Rule, rule_for},
    plan::StubPlan,
};
use metrilark_core::config::PostgresSettings;
use metrilark_identity::RawToken;
use metrilark_storage::{auth::PgAuth, janitor::PgJanitor, projects::ProjectInput};
use sqlx::PgPool;
use uuid::Uuid;

fn rule(name: &str) -> &'static Rule {
    rule_for(name).expect("matrix")
}
fn settings(role: &str) -> PostgresSettings {
    let port = std::env::var("METRILARK_AUTH_TEST_PG_PORT")
        .expect("dedicated PG port")
        .parse()
        .expect("port");
    PostgresSettings {
        host: "127.0.0.1".into(),
        port,
        user: role.into(),
        database: std::env::var("METRILARK_AUTH_TEST_PG_DATABASE").unwrap_or("metrilark".into()),
        max_connections: 8,
        acquire_timeout_ms: 5000,
        password: Some("fixture-only-unused-trust-password".into()),
        password_file: None,
    }
}

struct World {
    db: PgPool,
    project: Uuid,
    environment: Uuid,
}
impl World {
    async fn new() -> Self {
        let config = settings("cp_api");
        let db = PgPool::connect(&format!(
            "postgres://postgres@127.0.0.1:{}/{}",
            config.port, config.database
        ))
        .await
        .expect("fixture DB");
        let projects = PgAuth::new(&config).expect("auth").projects();
        let token = RawToken::generate().expect("entropy");
        let digest = token.session_digest();
        let email = format!("diag-clean-{}@example.test", Uuid::new_v4());
        let user: Uuid = sqlx::query_scalar(
            "INSERT INTO public.user(email,email_canonical,name) VALUES ($1,$1,'Cleanup') RETURNING id",
        )
        .bind(email)
        .fetch_one(&db)
        .await
        .expect("user");
        sqlx::query("INSERT INTO public.auth_session(id_hash,user_id,idle_expires_at,absolute_expires_at,reauth_at,amr,device_label) VALUES ($1,$2,now()+interval '1 day',now()+interval '2 days',now(),ARRAY['password'],'Fixture')")
            .bind(digest.as_bytes().as_slice())
            .bind(user)
            .execute(&db)
            .await
            .expect("session");
        let mut tx = db.begin().await.expect("tx");
        let org: Uuid = sqlx::query_scalar(
            "INSERT INTO public.organization(name,created_by,trial_eligible) VALUES ('Cleanup org',$1,true) RETURNING id",
        )
        .bind(user)
        .fetch_one(&mut *tx)
        .await
        .expect("org");
        sqlx::query(
            "INSERT INTO public.membership(organization_id,user_id,role) VALUES ($1,$2,'owner')",
        )
        .bind(org)
        .bind(user)
        .execute(&mut *tx)
        .await
        .expect("owner");
        tx.commit().await.expect("org commit");
        let project = projects
            .create_project(
                &digest,
                rule("createProject"),
                org,
                &ProjectInput {
                    name: "Cleanup".into(),
                    timezone: "UTC".into(),
                    domains: vec![],
                },
                &StubPlan,
            )
            .await
            .expect("project")
            .id;
        let environment: Uuid = sqlx::query_scalar(
            "SELECT id FROM public.environment WHERE project_id=$1 AND kind='production'",
        )
        .bind(project)
        .fetch_one(&db)
        .await
        .expect("environment");
        Self {
            db,
            project,
            environment,
        }
    }
}

#[tokio::test]
#[ignore = "requires owned PostgreSQL LOGIN roles"]
async fn night_cleanup_deletes_on_and_past_retention_boundaries() {
    let w = World::new().await;
    let now = Utc::now();
    let hour_boundary = (now - Duration::hours(48))
        .duration_trunc(Duration::hours(1))
        .expect("hour");
    let hour_older = hour_boundary - Duration::hours(1);
    let hour_kept = hour_boundary + Duration::hours(1);
    sqlx::query(
        "INSERT INTO public.ingest_outcome_hourly(
            project_id,environment_id,source_class,hour_utc,outcome,events
         ) VALUES
            ($1,$2,'trusted_server',$3,'accepted',1),
            ($1,$2,'trusted_server',$4,'accepted',1),
            ($1,$2,'trusted_server',$5,'accepted',1)",
    )
    .bind(w.project)
    .bind(w.environment)
    .bind(hour_older)
    .bind(hour_boundary)
    .bind(hour_kept)
    .execute(&w.db)
    .await
    .expect("hourly");
    sqlx::query(
        "INSERT INTO public.ingest_outcome_flush(instance_id,flushed_at) VALUES
            ('clean-outcome-older',$1),('clean-outcome-old',$2),('clean-outcome-keep',$3)",
    )
    .bind(now - Duration::days(7) - Duration::seconds(1))
    .bind(now - Duration::days(7))
    .bind(now - Duration::days(7) + Duration::seconds(1))
    .execute(&w.db)
    .await
    .expect("outcome flush");
    for patch in [7i16, 8, 9] {
        sqlx::query(
            "INSERT INTO public.sdk_release(sdk_name,major,minor,patch,released_at)
             VALUES ('node',9,9,$1,now()) ON CONFLICT DO NOTHING",
        )
        .bind(patch)
        .execute(&w.db)
        .await
        .expect("release");
    }
    let sdk_boundary = (now - Duration::days(30))
        .duration_trunc(Duration::hours(1))
        .expect("sdk hour");
    let sdk_older = sdk_boundary - Duration::hours(1);
    let sdk_kept = sdk_boundary + Duration::hours(1);
    sqlx::query(
        "INSERT INTO public.sdk_version_seen(
            project_id,environment_id,source_class,sdk_name,major,minor,patch,
            first_seen_at,last_seen_at,hours_seen
         ) VALUES
            ($1,$2,'trusted_server','node',9,9,9,$3,$3,1),
            ($1,$2,'trusted_server','node',9,9,7,$4,$4,1),
            ($1,$2,'trusted_server','node',9,9,8,$5,$5,1)",
    )
    .bind(w.project)
    .bind(w.environment)
    .bind(sdk_boundary)
    .bind(sdk_older)
    .bind(sdk_kept)
    .execute(&w.db)
    .await
    .expect("sdk seen");
    sqlx::query(
        "INSERT INTO public.sdk_seen_flush(instance_id,flushed_at) VALUES
            ('clean-sdk-older',$1),('clean-sdk-old',$2),('clean-sdk-keep',$3)",
    )
    .bind(now - Duration::days(7) - Duration::seconds(1))
    .bind(now - Duration::days(7))
    .bind(now - Duration::days(7) + Duration::seconds(1))
    .execute(&w.db)
    .await
    .expect("sdk flush");

    let janitor = PgJanitor::new(&settings("cp_janitor")).expect("janitor");
    let counts = janitor.run_at_for_test(now).await.expect("sweep");
    assert!(counts.ingest_outcome_hourly >= 1);
    assert!(counts.ingest_outcome_flush >= 1);
    assert!(counts.sdk_version_seen >= 1);
    assert!(counts.sdk_seen_flush >= 1);

    let hourly_gone: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.ingest_outcome_hourly WHERE project_id=$1 AND hour_utc=ANY($2)",
    )
    .bind(w.project)
    .bind(&[hour_older, hour_boundary][..])
    .fetch_one(&w.db)
    .await
    .expect("deleted hourly");
    assert_eq!(hourly_gone, 0);
    let hourly_kept: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.ingest_outcome_hourly WHERE project_id=$1 AND hour_utc=$2",
    )
    .bind(w.project)
    .bind(hour_kept)
    .fetch_one(&w.db)
    .await
    .expect("kept hourly");
    assert_eq!(hourly_kept, 1);

    let outcome_gone: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.ingest_outcome_flush WHERE instance_id=ANY($1)",
    )
    .bind(&["clean-outcome-older", "clean-outcome-old"][..])
    .fetch_one(&w.db)
    .await
    .expect("outcome deleted");
    assert_eq!(outcome_gone, 0);
    let outcome_keep: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.ingest_outcome_flush WHERE instance_id='clean-outcome-keep'",
    )
    .fetch_one(&w.db)
    .await
    .expect("outcome keep");
    assert_eq!(outcome_keep, 1);

    let sdk_gone: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.sdk_version_seen WHERE project_id=$1 AND patch=ANY($2)",
    )
    .bind(w.project)
    .bind(&[7i16, 9][..])
    .fetch_one(&w.db)
    .await
    .expect("sdk deleted");
    assert_eq!(sdk_gone, 0);
    let sdk_keep: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.sdk_version_seen WHERE project_id=$1 AND patch=8",
    )
    .bind(w.project)
    .fetch_one(&w.db)
    .await
    .expect("sdk keep");
    assert_eq!(sdk_keep, 1);

    let sdk_flush_gone: i64 =
        sqlx::query_scalar("SELECT count(*) FROM public.sdk_seen_flush WHERE instance_id=ANY($1)")
            .bind(&["clean-sdk-older", "clean-sdk-old"][..])
            .fetch_one(&w.db)
            .await
            .expect("sdk flush deleted");
    assert_eq!(sdk_flush_gone, 0);
    let sdk_flush_keep: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.sdk_seen_flush WHERE instance_id='clean-sdk-keep'",
    )
    .fetch_one(&w.db)
    .await
    .expect("sdk flush keep");
    assert_eq!(sdk_flush_keep, 1);
}

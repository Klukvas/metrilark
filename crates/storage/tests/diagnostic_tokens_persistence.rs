//! 3-06 S4: createDiagnosticToken against real cp_api (replace + hourly limit).
#![cfg(feature = "test-hooks")]
use chrono::Utc;
use metrilark_control::{
    authz::{Rule, rule_for},
    plan::StubPlan,
};
use metrilark_core::config::PostgresSettings;
use metrilark_identity::{RawToken, SessionDigest};
use metrilark_storage::{
    auth::PgAuth,
    janitor::PgJanitor,
    projects::{DiagnosticTokenInput, PgProjects, ProjectError, ProjectInput},
};
use sqlx::PgPool;
use uuid::Uuid;

struct World {
    db: PgPool,
    projects: PgProjects,
    digest: SessionDigest,
    org: Uuid,
    project: Uuid,
    user: Uuid,
}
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
        let email = format!("diag306-{}@example.test", Uuid::new_v4());
        let user = sqlx::query_scalar(
            "INSERT INTO public.user(email,email_canonical,name) VALUES ($1,$1,'Diag owner') RETURNING id",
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
        let org = sqlx::query_scalar(
            "INSERT INTO public.organization(name,created_by,trial_eligible) VALUES ('Diag org',$1,true) RETURNING id",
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
                    name: "Diag".into(),
                    timezone: "UTC".into(),
                    domains: vec![],
                },
                &StubPlan,
            )
            .await
            .expect("project")
            .id;
        Self {
            db,
            projects,
            digest,
            org,
            project,
            user,
        }
    }
    async fn create(&self) -> Result<String, ProjectError> {
        self.projects
            .create_diagnostic_token(
                &self.digest,
                rule("createDiagnosticToken"),
                self.org,
                self.project,
                &DiagnosticTokenInput {
                    environment: "production".into(),
                    source_class: "public_browser".into(),
                },
            )
            .await
            .map(|created| {
                assert!(!format!("{created:?}").contains("mlk_"));
                assert_eq!(created.view.max_events, 10);
                assert!(created.token.starts_with("mlk_prod_dt_"));
                created.token
            })
    }
}

#[tokio::test]
#[ignore = "requires owned PostgreSQL LOGIN roles"]
async fn replace_marks_the_previous_active_token() {
    let w = World::new().await;
    let first = w.create().await.expect("first");
    let second = w.create().await.expect("second");
    assert_ne!(first, second);
    let (active, replaced): (i64, i64) = sqlx::query_as(
        "SELECT
            count(*) FILTER (WHERE replaced_at IS NULL),
            count(*) FILTER (WHERE replaced_at IS NOT NULL)
         FROM public.diagnostic_token WHERE project_id=$1",
    )
    .bind(w.project)
    .fetch_one(&w.db)
    .await
    .expect("counts");
    assert_eq!((active, replaced), (1, 1));
}

#[tokio::test]
#[ignore = "requires owned PostgreSQL LOGIN roles"]
async fn the_twenty_first_token_in_an_hour_is_rate_limited() {
    let w = World::new().await;
    for index in 0..20 {
        w.create()
            .await
            .unwrap_or_else(|error| panic!("issue {index}: {error}"));
    }
    let err = w.create().await.expect_err("21st");
    assert!(
        matches!(
            err,
            ProjectError::RateLimited {
                scope: "project",
                ..
            }
        ),
        "{err:?}"
    );
}

#[tokio::test]
#[ignore = "requires owned PostgreSQL LOGIN roles"]
async fn parallel_issuance_at_hourly_boundary_admits_exactly_one() {
    let w = World::new().await;
    for index in 0..19 {
        w.create()
            .await
            .unwrap_or_else(|error| panic!("seed {index}: {error}"));
    }
    let (a, b) = tokio::join!(w.create(), w.create());
    assert_eq!(
        usize::from(a.is_ok()) + usize::from(b.is_ok()),
        1,
        "{a:?} / {b:?}"
    );
    assert!(
        matches!(
            a,
            Err(ProjectError::RateLimited {
                scope: "project",
                ..
            })
        ) || matches!(
            b,
            Err(ProjectError::RateLimited {
                scope: "project",
                ..
            })
        ),
        "{a:?} / {b:?}"
    );
    let recent: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.diagnostic_token WHERE project_id=$1 AND created_at>now()-interval '1 hour'",
    )
    .bind(w.project)
    .fetch_one(&w.db)
    .await
    .expect("hourly count");
    assert_eq!(recent, 20);
}

#[tokio::test]
#[ignore = "requires owned PostgreSQL LOGIN roles"]
async fn janitor_deletes_only_aged_rows_without_reading_token_hash() {
    let w = World::new().await;
    let _ = w.create().await.expect("fresh");
    let old: Uuid = sqlx::query_scalar(
        "INSERT INTO public.diagnostic_token(
            project_id,environment_id,source_class,token_hash,expires_at,replaced_at,created_by,created_at
         ) SELECT $1,e.id,'trusted_server',decode(repeat('ab',32),'hex'),
            now()-interval '25 hours',now()-interval '25 hours',$2,now()-interval '26 hours'
         FROM public.environment e WHERE e.project_id=$1 AND e.kind='production'
         RETURNING id",
    )
    .bind(w.project)
    .bind(w.user)
    .fetch_one(&w.db)
    .await
    .expect("aged token");
    let janitor = PgJanitor::new(&settings("cp_janitor")).expect("janitor");
    let counts = janitor.run_at_for_test(Utc::now()).await.expect("sweep");
    assert!(counts.diagnostic_tokens >= 1);
    let aged_gone: bool =
        sqlx::query_scalar("SELECT count(*)=0 FROM public.diagnostic_token WHERE id=$1")
            .bind(old)
            .fetch_one(&w.db)
            .await
            .expect("aged");
    assert!(aged_gone);
    let fresh_kept: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.diagnostic_token WHERE project_id=$1 AND replaced_at IS NULL",
    )
    .bind(w.project)
    .fetch_one(&w.db)
    .await
    .expect("fresh");
    assert_eq!(fresh_kept, 1);
}

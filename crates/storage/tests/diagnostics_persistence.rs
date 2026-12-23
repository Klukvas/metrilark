//! 3-06 S5: getDiagnostics CP reads under cp_api (no token_hash; flush + tokens + sdk).
#![cfg(feature = "test-hooks")]
use metrilark_control::{
    authz::{Rule, rule_for},
    plan::StubPlan,
};
use metrilark_core::config::PostgresSettings;
use metrilark_identity::{RawToken, SessionDigest};
use metrilark_storage::{
    auth::PgAuth,
    projects::{DiagnosticTokenInput, PgProjects, ProjectInput},
};
use sqlx::PgPool;
use uuid::Uuid;

struct World {
    db: PgPool,
    projects: PgProjects,
    digest: SessionDigest,
    org: Uuid,
    project: Uuid,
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
        let email = format!("diag-s5-{}@example.test", Uuid::new_v4());
        let user: Uuid = sqlx::query_scalar(
            "INSERT INTO public.user(email,email_canonical,name) VALUES ($1,$1,'Diag S5') RETURNING id",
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
            "INSERT INTO public.organization(name,created_by,trial_eligible) VALUES ('Diag S5 org',$1,true) RETURNING id",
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
                    name: "Diag S5".into(),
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
        }
    }
}

#[tokio::test]
#[ignore = "requires owned PostgreSQL LOGIN roles"]
async fn diagnostics_cp_reads_tokens_and_flush_without_token_hash() {
    let w = World::new().await;
    // Fresh flush heartbeat so check_unavailable is not forced by empty flush table.
    sqlx::query(
        "INSERT INTO public.ingest_outcome_flush(instance_id, flushed_at) VALUES ('diag-s5', now())
         ON CONFLICT (instance_id) DO UPDATE SET flushed_at=excluded.flushed_at",
    )
    .execute(&w.db)
    .await
    .expect("flush");
    w.projects
        .create_diagnostic_token(
            &w.digest,
            rule("createDiagnosticToken"),
            w.org,
            w.project,
            &DiagnosticTokenInput {
                environment: "production".into(),
                source_class: "public_browser".into(),
            },
        )
        .await
        .expect("token");

    let snap = w
        .projects
        .diagnostics_cp(
            &w.digest,
            rule("getDiagnostics"),
            w.org,
            w.project,
            "production",
        )
        .await
        .expect("snapshot");
    assert!(snap.ingest_outcome_flushed_at.is_some());
    assert_eq!(snap.tokens.len(), 1);
    assert_eq!(snap.tokens[0].source_class, "public_browser");
    assert!(snap.tokens[0].replaced_at.is_none());
    // Debug of the snapshot must never reveal a raw token or hash bytes.
    let debug = format!("{snap:?}");
    assert!(!debug.contains("token_hash"));
    assert!(!debug.contains("mlk_"));
}

#[tokio::test]
#[ignore = "requires owned PostgreSQL LOGIN roles"]
async fn diagnostics_cp_hides_nothing_from_other_generation_scope() {
    // Generation is returned for CH scope; reader itself is project-scoped.
    let w = World::new().await;
    let snap = w
        .projects
        .diagnostics_cp(
            &w.digest,
            rule("getDiagnostics"),
            w.org,
            w.project,
            "staging",
        )
        .await
        .expect("snapshot");
    assert!(snap.generation >= 1);
    assert_eq!(snap.environment, "staging");
}

//! Part B of 1-06, using the real cp_api LOGIN on a disposable PostgreSQL 18.
#![cfg(feature = "test-hooks")]
use chrono::{Duration, Utc};
use metrilark_control::{
    authz::{Denial, Role, Rule, rule_for},
    plan::StubPlan,
};
use metrilark_core::config::PostgresSettings;
use metrilark_identity::{RawToken, SessionDigest};
use metrilark_storage::{
    auth::PgAuth,
    projects::{BackendKeyCreated, BackendKeyInput, PgProjects, ProjectError, ProjectInput},
};
use sqlx::PgPool;
use uuid::Uuid;

struct World {
    db: PgPool,
    projects: PgProjects,
    user: Uuid,
    digest: SessionDigest,
    org: Uuid,
    project: Uuid,
}
fn rule(name: &str) -> &'static Rule {
    rule_for(name).expect("matrix")
}
fn input(environment: &str) -> BackendKeyInput {
    BackendKeyInput {
        environment: environment.into(),
        name: "worker".into(),
        expires_at: None,
    }
}
impl World {
    async fn new() -> Self {
        let port = std::env::var("METRILARK_AUTH_TEST_PG_PORT")
            .expect("dedicated PG port")
            .parse()
            .expect("port");
        let database =
            std::env::var("METRILARK_AUTH_TEST_PG_DATABASE").unwrap_or("metrilark".into());
        let db = PgPool::connect(&format!("postgres://postgres@127.0.0.1:{port}/{database}"))
            .await
            .expect("fixture DB");
        let config = PostgresSettings {
            host: "127.0.0.1".into(),
            port,
            user: "cp_api".into(),
            database,
            max_connections: 8,
            acquire_timeout_ms: 5000,
            password: Some("fixture-only-unused-trust-password".into()),
            password_file: None,
        };
        let projects = PgAuth::new(&config).expect("auth").projects();
        let token = RawToken::generate().expect("entropy");
        let digest = token.session_digest();
        let email = format!("backend106-{}@example.test", Uuid::new_v4());
        let user=sqlx::query_scalar("INSERT INTO public.user(email,email_canonical,name) VALUES ($1,$1,'Keys owner') RETURNING id").bind(email).fetch_one(&db).await.expect("user");
        sqlx::query("INSERT INTO public.auth_session(id_hash,user_id,idle_expires_at,absolute_expires_at,reauth_at,amr,device_label) VALUES ($1,$2,now()+interval '1 day',now()+interval '2 days',now(),ARRAY['password'],'Fixture')").bind(digest.as_bytes().as_slice()).bind(user).execute(&db).await.expect("session");
        let mut tx = db.begin().await.expect("tx");
        let org=sqlx::query_scalar("INSERT INTO public.organization(name,created_by,trial_eligible) VALUES ('Backend keys org',$1,true) RETURNING id").bind(user).fetch_one(&mut *tx).await.expect("org");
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
                    name: "Backend keys".into(),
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
            user,
            digest,
            org,
            project,
        }
    }
    async fn create(&self, env: &str) -> Result<BackendKeyCreated, ProjectError> {
        self.projects
            .create_backend_key(
                &self.digest,
                rule("createBackendKey"),
                self.org,
                self.project,
                &input(env),
            )
            .await
    }
    async fn list(&self, env: Option<&str>) -> Vec<metrilark_storage::projects::BackendKeyView> {
        self.projects
            .list_backend_keys(
                &self.digest,
                rule("listBackendKeys"),
                self.org,
                self.project,
                env,
            )
            .await
            .expect("list")
    }
    async fn revoke(&self, id: Uuid) -> Result<(), ProjectError> {
        self.projects
            .revoke_backend_key(
                &self.digest,
                rule("revokeBackendKey"),
                self.org,
                self.project,
                id,
            )
            .await
    }
}

#[tokio::test]
#[ignore = "requires owned PostgreSQL LOGIN roles"]
async fn issuance_hash_scope_flags_and_audit_do_not_disclose_secret() {
    let w = World::new().await;
    let first = w.create("production").await.expect("issued");
    assert!(first.secret.starts_with("mlk_prod_sk_"));
    assert_eq!(first.secret.len(), 61);
    assert_eq!(
        first.key.display_suffix,
        first.secret[first.secret.len() - 4..]
    );
    assert_eq!(first.key.scopes, vec!["ingest:write"]);
    assert!(!first.key.unused_90d);
    assert!(first.key.browser_use_seen_at.is_none());
    let row: (Vec<u8>, String) = sqlx::query_as(
        "SELECT secret_hash,to_jsonb(k)::text FROM public.backend_key k WHERE id=$1",
    )
    .bind(first.key.id)
    .fetch_one(&w.db)
    .await
    .expect("stored key");
    assert_eq!(row.0.len(), 32);
    assert!(!row.1.contains(&first.secret));
    let audit: String = sqlx::query_scalar(
        "SELECT details::text FROM public.audit_event WHERE target_id=$1 AND action='key.created'",
    )
    .bind(first.key.id)
    .fetch_one(&w.db)
    .await
    .expect("created audit");
    let details: serde_json::Value = serde_json::from_str(&audit).unwrap();
    assert_eq!(details["environment"], "production");
    assert_eq!(details["scopes"], serde_json::json!(["ingest:write"]));
    assert_eq!(details["display_suffix"], first.key.display_suffix);
    assert!(!audit.contains(&first.secret));
    assert!(!format!("{first:?}").contains(&first.secret));
    sqlx::query("UPDATE public.backend_key SET created_at=now()-interval '90 days',browser_use_seen_at=date_trunc('hour',now()) WHERE id=$1").bind(first.key.id).execute(&w.db).await.expect("old unused fixture");
    let listed = w.list(Some("production")).await;
    assert!(listed[0].unused_90d);
    assert!(listed[0].browser_use_seen_at.is_some());
    sqlx::query("UPDATE public.backend_key SET last_used_at=now()-interval '89 days' WHERE id=$1")
        .bind(first.key.id)
        .execute(&w.db)
        .await
        .expect("recent fixture");
    assert!(!w.list(None).await[0].unused_90d);
    let fresh = w.create("staging").await.expect("staging issued");
    assert!(fresh.secret.starts_with("mlk_stg_sk_"));
    assert!(fresh.key.browser_use_seen_at.is_none());
    assert_eq!(w.list(Some("production")).await.len(), 1);
}

#[tokio::test]
#[ignore = "requires owned PostgreSQL LOGIN roles"]
async fn active_limit_excludes_expired_revoked_and_serializes_two_issuers() {
    let w = World::new().await;
    let expired = w.create("production").await.expect("expired fixture key");
    sqlx::query("UPDATE public.backend_key SET expires_at=now()-interval '1 day' WHERE id=$1")
        .bind(expired.key.id)
        .execute(&w.db)
        .await
        .expect("expire fixture key");
    let revoked = w.create("production").await.unwrap();
    w.revoke(revoked.key.id).await.unwrap();
    for _ in 0..4 {
        w.create("production").await.unwrap();
    }
    let (a, b) = tokio::join!(w.create("production"), w.create("production"));
    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
    assert!(
        matches!(a, Err(ProjectError::LimitExceeded))
            || matches!(b, Err(ProjectError::LimitExceeded))
    );
    assert!(matches!(
        w.create("production").await,
        Err(ProjectError::LimitExceeded)
    ));
    w.create("staging")
        .await
        .expect("environment has own limit");
    let active:i64=sqlx::query_scalar("SELECT count(*) FROM public.backend_key k JOIN public.environment e ON e.id=k.environment_id WHERE e.project_id=$1 AND e.kind='production' AND k.revoked_at IS NULL AND (k.expires_at IS NULL OR k.expires_at>now())").bind(w.project).fetch_one(&w.db).await.unwrap();
    assert_eq!(active, 5);
}

#[tokio::test]
#[ignore = "requires owned PostgreSQL LOGIN roles"]
async fn step_up_role_idor_and_repeat_revoke_are_enforced() {
    let w = World::new().await;
    let foreign = World::new().await;
    let key = w.create("production").await.unwrap();
    let other = foreign.create("staging").await.unwrap();
    sqlx::query("UPDATE public.auth_session SET reauth_at=to_timestamp(0) WHERE user_id=$1")
        .bind(w.user)
        .execute(&w.db)
        .await
        .unwrap();
    assert!(matches!(
        w.create("production").await,
        Err(ProjectError::ReauthenticationRequired)
    ));
    assert!(matches!(
        w.revoke(other.key.id).await,
        Err(ProjectError::NotFound)
    ));
    assert!(matches!(
        w.projects
            .create_backend_key(
                &w.digest,
                rule("createBackendKey"),
                w.org,
                foreign.project,
                &input("staging")
            )
            .await,
        Err(ProjectError::NotFound)
    ));
    w.revoke(key.key.id)
        .await
        .expect("protective action without stepup");
    let before = w.list(None).await[0].revoked_at;
    w.revoke(key.key.id).await.expect("idempotent revoke");
    assert_eq!(before, w.list(None).await[0].revoked_at);
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.audit_event WHERE action='key.revoked' AND target_id=$1",
    )
    .bind(key.key.id)
    .fetch_one(&w.db)
    .await
    .unwrap();
    assert_eq!(count, 1);
    assert!(foreign.list(None).await[0].revoked_at.is_none());
    sqlx::query(
        "INSERT INTO public.membership(organization_id,user_id,role) VALUES ($1,$2,'viewer')",
    )
    .bind(w.org)
    .bind(foreign.user)
    .execute(&w.db)
    .await
    .unwrap();
    for name in ["listBackendKeys", "createBackendKey", "revokeBackendKey"] {
        let error = w
            .projects
            .list_backend_keys(&foreign.digest, rule(name), w.org, w.project, None)
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            ProjectError::Denied(Denial::InsufficientRole(Role::Admin))
        ));
    }
    sqlx::query("UPDATE public.backend_key SET revoked_at=now()-interval '31 days' WHERE id=$1")
        .bind(key.key.id)
        .execute(&w.db)
        .await
        .unwrap();
    assert!(w.list(None).await.is_empty());
    w.revoke(key.key.id)
        .await
        .expect("old revoke still idempotent");
}

#[tokio::test]
#[ignore = "requires owned PostgreSQL LOGIN roles"]
async fn old_active_keys_remain_discoverable_ahead_of_capped_history() {
    let w = World::new().await;
    let production = w.create("production").await.expect("active production");
    let staging = w.create("staging").await.expect("active staging");
    sqlx::query(
        "UPDATE public.backend_key SET created_at=now()-interval '200 days' WHERE id=ANY($1)",
    )
    .bind(vec![production.key.id, staging.key.id])
    .execute(&w.db)
    .await
    .expect("old active fixture");
    // 120 newer historical rows per environment, split between expired and revoked.
    sqlx::query("INSERT INTO public.backend_key(environment_id,name,prefix,secret_hash,display_suffix,created_at,expires_at,revoked_at,revoke_reason) SELECT e.id,'History',CASE WHEN e.kind='production' THEN 'mlk_prod_sk_' ELSE 'mlk_stg_sk_' END,decode(md5(e.id::text||n::text)||md5(n::text||e.id::text),'hex'),'0000',now()-(n/2)*interval '1 second',CASE WHEN n%2=1 THEN now()-interval '1 day' ELSE NULL END,CASE WHEN n%2=0 THEN now()-interval '1 day' ELSE NULL END,CASE WHEN n%2=0 THEN 'user' ELSE NULL END FROM public.environment e CROSS JOIN generate_series(1,120) n WHERE e.project_id=$1")
        .bind(w.project).execute(&w.db).await.expect("large history fixture");
    let all = w.list(None).await;
    assert_eq!(all.len(), 100);
    let first: std::collections::BTreeSet<_> = all[..2].iter().map(|key| key.id).collect();
    assert_eq!(
        first,
        [production.key.id, staging.key.id].into_iter().collect()
    );
    for (environment, active) in [
        ("production", production.key.id),
        ("staging", staging.key.id),
    ] {
        let filtered = w.list(Some(environment)).await;
        assert_eq!(filtered.len(), 100);
        assert_eq!(filtered[0].id, active);
        assert!(filtered.iter().all(|key| key.environment == environment));
        assert!(
            filtered[1..]
                .windows(2)
                .all(|keys| (keys[0].created_at, keys[0].id) >= (keys[1].created_at, keys[1].id))
        );
    }
    w.revoke(production.key.id)
        .await
        .expect("discovered active key can be revoked");
    assert_eq!(w.list(None).await[0].id, staging.key.id);
}

#[tokio::test]
#[ignore = "requires owned PostgreSQL LOGIN roles"]
async fn key_expiry_rejects_database_now_and_past_without_issuing() {
    let w = World::new().await;
    let now: chrono::DateTime<Utc> = sqlx::query_scalar("SELECT now()")
        .fetch_one(&w.db)
        .await
        .expect("database clock");
    for expires_at in [now - Duration::days(1), now] {
        let result = w
            .projects
            .create_backend_key(
                &w.digest,
                rule("createBackendKey"),
                w.org,
                w.project,
                &BackendKeyInput {
                    expires_at: Some(expires_at),
                    ..input("production")
                },
            )
            .await;
        assert!(
            matches!(result, Err(ProjectError::Validation { path, code: "not_in_future" }) if path == "/expires_at")
        );
    }
    assert!(w.list(None).await.is_empty());
    let result = w
        .projects
        .create_backend_key(
            &w.digest,
            rule("createBackendKey"),
            w.org,
            w.project,
            &BackendKeyInput {
                expires_at: Some(now + Duration::days(1)),
                ..input("production")
            },
        )
        .await
        .expect("future key");
    assert_eq!(result.key.expires_at, Some(now + Duration::days(1)));
}

#[tokio::test]
#[ignore = "requires owned PostgreSQL LOGIN roles"]
async fn unused_keys_require_active_credentials_and_history_has_a_thirty_day_window() {
    let w = World::new().await;
    let key = w.create("production").await.expect("key");
    for (age, last_used, revoked, expired, expected) in [
        ("90 days", None, false, false, true),
        ("89 days 23 hours", None, false, false, false),
        ("100 days", Some("91 days"), false, false, true),
        ("100 days", Some("91 days"), true, false, false),
        ("100 days", Some("91 days"), false, true, false),
    ] {
        sqlx::query("UPDATE public.backend_key SET created_at=now()-$2::interval,last_used_at=CASE WHEN $3::text IS NULL THEN NULL ELSE now()-$3::interval END,revoked_at=CASE WHEN $4 THEN now() ELSE NULL END,revoke_reason=CASE WHEN $4 THEN 'user' ELSE NULL END,expires_at=CASE WHEN $5 THEN now()-interval '1 hour' ELSE NULL END WHERE id=$1")
            .bind(key.key.id).bind(age).bind(last_used).bind(revoked).bind(expired)
            .execute(&w.db).await.expect("key status fixture");
        let listed = w.list(None).await;
        assert_eq!(listed.len(), 1);
        assert_eq!(
            listed[0].unused_90d, expected,
            "age={age} last_used={last_used:?} revoked={revoked} expired={expired}"
        );
    }
    for (revoked, age, visible) in [
        (false, "29 days", true),
        (false, "31 days", false),
        (true, "29 days", true),
        (true, "31 days", false),
    ] {
        sqlx::query("UPDATE public.backend_key SET expires_at=now()-$2::interval,revoked_at=CASE WHEN $3 THEN now()-$2::interval ELSE NULL END,revoke_reason=CASE WHEN $3 THEN 'user' ELSE NULL END WHERE id=$1")
            .bind(key.key.id).bind(age).bind(revoked).execute(&w.db).await.expect("history fixture");
        assert_eq!(
            !w.list(None).await.is_empty(),
            visible,
            "revoked={revoked} age={age}"
        );
    }
    // For revoked keys the retention clock is revoked_at, even if expiry was long ago.
    sqlx::query("UPDATE public.backend_key SET expires_at=now()-interval '100 days',revoked_at=now(),revoke_reason='user' WHERE id=$1")
        .bind(key.key.id).execute(&w.db).await.expect("revoked history clock");
    assert_eq!(w.list(None).await.len(), 1);
}

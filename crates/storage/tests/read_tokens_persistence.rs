//! Read-only API tokens (ADR-0013), using the real LOGIN roles on a disposable
//! PostgreSQL 18.
#![cfg(feature = "test-hooks")]
use metrilark_control::{
    authz::{Denial, Role, Rule, rule_for},
    plan::StubPlan,
    read_token::{Input, lookup_hash},
};
use metrilark_core::config::PostgresSettings;
use metrilark_identity::{RawToken, SessionDigest, SessionKeys, StoredPassword};
use metrilark_storage::{
    auth::{NewSession, PgAuth},
    janitor::PgJanitor,
    operator::PgOperator,
    projects::{PgProjects, ProjectError, ProjectInput},
    tenancy::{PgTenancy, ReadToken, ReadTokenCreated, TenancyError},
};
use sqlx::PgPool;
use std::sync::Arc;
use uuid::Uuid;

fn settings(role: &str) -> PostgresSettings {
    PostgresSettings {
        host: "127.0.0.1".into(),
        port: std::env::var("METRILARK_AUTH_TEST_PG_PORT")
            .expect("dedicated PG port")
            .parse()
            .expect("port"),
        user: role.into(),
        database: std::env::var("METRILARK_AUTH_TEST_PG_DATABASE").unwrap_or("metrilark".into()),
        max_connections: 8,
        acquire_timeout_ms: 5000,
        password: Some("fixture-only-unused-trust-password".into()),
        password_file: None,
    }
}
fn rule(name: &str) -> &'static Rule {
    rule_for(name).expect("matrix")
}
fn input() -> Input {
    Input {
        name: "assistant".into(),
        expires_at: None,
    }
}

#[derive(Clone)]
struct Person {
    id: Uuid,
    digest: SessionDigest,
}
struct World {
    db: PgPool,
    auth: PgAuth,
    tenancy: PgTenancy,
    projects: PgProjects,
    owner: Person,
    member: Person,
    org: Uuid,
    project: Uuid,
}

async fn person(db: &PgPool) -> Person {
    let digest = RawToken::generate().expect("entropy").session_digest();
    let email = format!("read-token-{}@example.test", Uuid::new_v4());
    let id = sqlx::query_scalar(
        "INSERT INTO public.user(email,email_canonical,name) VALUES ($1,$1,'Reader') RETURNING id",
    )
    .bind(email)
    .fetch_one(db)
    .await
    .expect("user");
    let person = Person { id, digest };
    sign_in(db, &person).await;
    person
}
async fn sign_in(db: &PgPool, person: &Person) {
    sqlx::query("INSERT INTO public.auth_session(id_hash,user_id,idle_expires_at,absolute_expires_at,reauth_at,amr,device_label) VALUES ($1,$2,now()+interval '1 day',now()+interval '2 days',now(),ARRAY['password'],'Fixture')").bind(person.digest.as_bytes().as_slice()).bind(person.id).execute(db).await.expect("session");
}
async fn organization(db: &PgPool, owner: Uuid) -> Uuid {
    let mut tx = db.begin().await.expect("tx");
    let org = sqlx::query_scalar(
        "INSERT INTO public.organization(name,created_by) VALUES ('Read tokens',$1) RETURNING id",
    )
    .bind(owner)
    .fetch_one(&mut *tx)
    .await
    .expect("org");
    sqlx::query(
        "INSERT INTO public.membership(organization_id,user_id,role) VALUES ($1,$2,'owner')",
    )
    .bind(org)
    .bind(owner)
    .execute(&mut *tx)
    .await
    .expect("owner");
    tx.commit().await.expect("org commit");
    org
}

impl World {
    /// An owner, a viewer, one organization and one project.
    async fn new() -> Self {
        let config = settings("postgres");
        let db = PgPool::connect(&format!(
            "postgres://postgres@127.0.0.1:{}/{}",
            config.port, config.database
        ))
        .await
        .expect("fixture DB");
        let auth = PgAuth::new(&settings("cp_api")).expect("auth");
        let keys = SessionKeys::new(
            1,
            "fixture-master-key-00000000000000000000".into(),
            None,
            "fixture-suppression-key-000000000000000".into(),
        )
        .expect("keys");
        let (owner, member) = (person(&db).await, person(&db).await);
        let org = organization(&db, owner.id).await;
        let world = Self {
            tenancy: auth.tenancy(Arc::new(keys)),
            projects: auth.projects(),
            auth,
            db,
            owner,
            member,
            org,
            project: Uuid::nil(),
        };
        world.join(org, &world.member).await;
        let project = ProjectInput {
            name: "Reports".into(),
            timezone: "UTC".into(),
            domains: vec![],
        };
        let project = world
            .projects
            .create_project(
                &world.owner.digest,
                rule("createProject"),
                org,
                &project,
                &StubPlan,
            )
            .await
            .expect("project")
            .id;
        Self { project, ..world }
    }
    async fn join(&self, org: Uuid, who: &Person) {
        sqlx::query(
            "INSERT INTO public.membership(organization_id,user_id,role) VALUES ($1,$2,'viewer')",
        )
        .bind(org)
        .bind(who.id)
        .execute(&self.db)
        .await
        .expect("viewer");
    }
    async fn create(&self, who: &Person, org: Uuid) -> Result<ReadTokenCreated, TenancyError> {
        self.tenancy
            .create_read_token(&who.digest, rule("createReadToken"), org, &input())
            .await
    }
    async fn revoke(&self, who: &Person, org: Uuid, id: Uuid) -> Result<(), TenancyError> {
        self.tenancy
            .revoke_read_token(&who.digest, rule("revokeReadToken"), org, id)
            .await
    }
    async fn find(&self, secret: &str) -> Option<ReadToken> {
        let hash = lookup_hash(secret).expect("well-formed token");
        self.tenancy.read_token(&hash).await.expect("lookup")
    }
    async fn reason(&self, id: Uuid) -> Option<String> {
        sqlx::query_scalar("SELECT revoke_reason FROM public.api_read_token WHERE id=$1")
            .bind(id)
            .fetch_one(&self.db)
            .await
            .expect("row")
    }
    async fn exists(&self, id: Uuid) -> bool {
        sqlx::query_scalar("SELECT count(*)=1 FROM public.api_read_token WHERE id=$1")
            .bind(id)
            .fetch_one(&self.db)
            .await
            .expect("count")
    }
    async fn set(&self, id: Uuid, assignment: &str) {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE public.api_read_token SET {assignment} WHERE id=$1"
        )))
        .bind(id)
        .execute(&self.db)
        .await
        .expect("fixture update");
    }
}

#[tokio::test]
#[ignore = "requires owned PostgreSQL LOGIN roles"]
async fn only_the_hash_is_stored_and_audit_has_no_secret() {
    let w = World::new().await;
    let created = w.create(&w.member, w.org).await.expect("issued");
    assert!(!format!("{created:?}").contains(&created.secret));
    assert!(created.secret.starts_with(&created.token.display_prefix));
    let days = (created.token.expires_at - created.token.created_at).num_days();
    assert_eq!(days, 90);
    let stored: String =
        sqlx::query_scalar("SELECT to_jsonb(t)::text FROM public.api_read_token t WHERE id=$1")
            .bind(created.token.id)
            .fetch_one(&w.db)
            .await
            .expect("row");
    assert!(!stored.contains(&created.secret[11..]));
    w.revoke(&w.member, w.org, created.token.id)
        .await
        .expect("revoke");
    w.revoke(&w.member, w.org, created.token.id)
        .await
        .expect("repeat");
    let audit: Vec<(String, Uuid, String, serde_json::Value)> = sqlx::query_as("SELECT action,actor_user_id,target_type,details FROM public.audit_event WHERE target_id=$1 ORDER BY at,action").bind(created.token.id).fetch_all(&w.db).await.expect("audit");
    let actions: Vec<&str> = audit.iter().map(|row| row.0.as_str()).collect();
    assert_eq!(actions, ["read_token.created", "read_token.revoked"]);
    assert!(
        audit
            .iter()
            .all(|row| row.1 == w.member.id && row.2 == "api_read_token")
    );
    assert_eq!(audit[0].3.as_object().expect("details").len(), 1);
    assert!(audit[0].3["expires_at"].is_string());
    assert_eq!(audit[1].3, serde_json::json!({}));
}

#[tokio::test]
#[ignore = "requires owned PostgreSQL LOGIN roles"]
async fn five_active_tokens_per_user_and_organization() {
    let w = World::new().await;
    let expired = w.create(&w.member, w.org).await.unwrap().token.id;
    w.set(
        expired,
        "created_at=now()-interval '2 days',expires_at=now()-interval '1 day'",
    )
    .await;
    let revoked = w.create(&w.member, w.org).await.unwrap().token.id;
    w.revoke(&w.member, w.org, revoked).await.unwrap();
    for _ in 0..4 {
        w.create(&w.member, w.org).await.unwrap();
    }
    let (a, b) = tokio::join!(w.create(&w.member, w.org), w.create(&w.member, w.org));
    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
    assert!(
        [a, b]
            .iter()
            .any(|r| matches!(r, Err(TenancyError::LimitExceeded)))
    );
    // Another user and another organization have their own five.
    w.create(&w.owner, w.org).await.expect("another user");
    let second = organization(&w.db, w.owner.id).await;
    w.join(second, &w.member).await;
    w.create(&w.member, second)
        .await
        .expect("another organization");
    let listed = w.tenancy.read_tokens(w.org, w.member.id).await.unwrap();
    assert_eq!(listed.len(), 7, "five active, one expired, one revoked");
    assert!(listed[..5].iter().all(|t| t.revoked_at.is_none()));
}

#[tokio::test]
#[ignore = "requires owned PostgreSQL LOGIN roles"]
async fn issuance_needs_step_up_and_a_token_belongs_to_its_user() {
    let w = World::new().await;
    let token = w.create(&w.member, w.org).await.unwrap().token.id;
    assert!(
        matches!(
            w.revoke(&w.owner, w.org, token).await,
            Err(TenancyError::NotFound)
        ),
        "even an owner does not see a member's token"
    );
    assert!(
        w.tenancy
            .read_tokens(w.org, w.owner.id)
            .await
            .unwrap()
            .is_empty()
    );
    sqlx::query("UPDATE public.auth_session SET reauth_at=to_timestamp(0) WHERE user_id=$1")
        .bind(w.member.id)
        .execute(&w.db)
        .await
        .unwrap();
    assert!(matches!(
        w.create(&w.member, w.org).await,
        Err(TenancyError::ReauthenticationRequired)
    ));
    w.revoke(&w.member, w.org, token)
        .await
        .expect("a protective action needs no step-up");
    let stranger = person(&w.db).await;
    assert!(matches!(
        w.create(&stranger, w.org).await,
        Err(TenancyError::Denied(Denial::NotMember))
    ));
}

#[tokio::test]
#[ignore = "requires owned PostgreSQL LOGIN roles"]
async fn a_token_reads_as_a_viewer_of_its_own_organization() {
    let w = World::new().await;
    let foreign = organization(&w.db, w.owner.id).await;
    let created = w.create(&w.owner, w.org).await.unwrap();
    let token = w.find(&created.secret).await.expect("live");
    let list = rule("listProjects");
    let projects = w.projects.list_projects(&token, list, w.org).await.unwrap();
    assert_eq!(projects.len(), 1);
    w.projects
        .get_project(&token, rule("getOverviewReport"), w.org, w.project)
        .await
        .expect("report admission");
    // The owner is a member there, the token is not.
    assert!(matches!(
        w.projects.list_projects(&token, list, foreign).await,
        Err(ProjectError::Denied(Denial::NotMember))
    ));
    assert!(matches!(
        w.tenancy.admit_read_token(list, foreign, &token).await,
        Err(TenancyError::Denied(Denial::NotMember))
    ));
    // The owner's role does not reach the token.
    let role = w.tenancy.admit_read_token(list, w.org, &token).await;
    assert_eq!(role.unwrap(), Role::Viewer);
    let admin = rule("listBackendKeys");
    assert!(matches!(
        w.projects.list_projects(&token, admin, w.org).await,
        Err(ProjectError::Denied(Denial::InsufficientRole(Role::Admin)))
    ));
    assert!(matches!(
        w.projects
            .list_projects(&token, rule("createReadToken"), w.org)
            .await,
        Err(ProjectError::ReauthenticationRequired)
    ));
    // Every read looks at the row again: a token revoked after the lookup is refused.
    w.revoke(&w.owner, w.org, created.token.id).await.unwrap();
    assert!(matches!(
        w.projects.list_projects(&token, list, w.org).await,
        Err(ProjectError::Unauthorized)
    ));
    assert!(w.find(&created.secret).await.is_none());
}

#[tokio::test]
#[ignore = "requires owned PostgreSQL LOGIN roles"]
async fn expiry_disabled_user_and_leaving_end_a_token() {
    let w = World::new().await;
    let created = w.create(&w.member, w.org).await.unwrap();
    let id = created.token.id;
    w.set(id, "created_at=now()-interval '1 day',expires_at=now()")
        .await;
    assert!(w.find(&created.secret).await.is_none(), "expired");
    w.set(id, "expires_at=now()+interval '1 day'").await;
    sqlx::query("INSERT INTO public.registry_hold(registry_seq,kind,user_id) VALUES((SELECT COALESCE(max(registry_seq),0)+1 FROM public.registry_hold),'user',$1)").bind(w.member.id).execute(&w.db).await.expect("hold");
    assert!(w.find(&created.secret).await.is_none(), "held user");
    sqlx::query("DELETE FROM public.registry_hold WHERE user_id=$1")
        .bind(w.member.id)
        .execute(&w.db)
        .await
        .unwrap();
    assert!(w.find(&created.secret).await.is_some());
    w.tenancy
        .remove_member(&w.owner.digest, rule("removeMember"), w.org, w.member.id)
        .await
        .expect("removed");
    assert!(w.find(&created.secret).await.is_none());
    w.join(w.org, &w.member).await;
    assert!(!w.exists(id).await, "a return does not revive the token");
}

#[tokio::test]
#[ignore = "requires owned PostgreSQL LOGIN roles"]
async fn password_change_recovery_operator_and_account_deletion_end_tokens() {
    let w = World::new().await;
    let password = StoredPassword {
        phc: "fixture-only-phc-never-an-actual-credential".into(),
        pepper_kid: 1,
    };
    let session = || NewSession {
        digest: RawToken::generate().expect("token").session_digest(),
        device_label: "Fixture".into(),
    };
    let others = w.create(&w.owner, w.org).await.unwrap().token.id;

    let changed = w.create(&w.member, w.org).await.unwrap().token.id;
    w.auth
        .change_password(
            &w.member.digest,
            &password,
            &session(),
            [0; 32],
            metrilark_storage::auth::GoogleLink::Remove,
        )
        .await
        .expect("password change");
    assert_eq!(w.reason(changed).await.as_deref(), Some("password_changed"));

    let member = Person {
        digest: RawToken::generate().unwrap().session_digest(),
        ..w.member.clone()
    };
    sign_in(&w.db, &member).await;
    let recovered = w.create(&member, w.org).await.unwrap().token.id;
    let letter = RawToken::generate().unwrap();
    sqlx::query("INSERT INTO public.one_time_token(kind,user_id,token_hash,expires_at) VALUES('recovery',$1,$2,now()+interval '30 minutes')").bind(member.id).bind(letter.digest().as_bytes().as_slice()).execute(&w.db).await.unwrap();
    w.auth
        .confirm_recovery(&letter.digest(), &password, &session(), [0; 32])
        .await
        .expect("recovery");
    assert_eq!(w.reason(recovered).await.as_deref(), Some("recovery"));

    let member = Person {
        digest: RawToken::generate().unwrap().session_digest(),
        ..member
    };
    sign_in(&w.db, &member).await;
    let stopped = w.create(&member, w.org).await.unwrap().token.id;
    PgOperator::new(&settings("cp_operator_cli"))
        .expect("operator")
        .revoke_user(member.id)
        .await
        .expect("operator revoke");
    assert_eq!(w.reason(stopped).await.as_deref(), Some("operator"));

    let member = Person {
        digest: RawToken::generate().unwrap().session_digest(),
        ..member
    };
    sign_in(&w.db, &member).await;
    let deleted = w.create(&member, w.org).await.unwrap().token.id;
    w.tenancy
        .delete_account(&member.digest)
        .await
        .expect("account deletion");
    for id in [changed, recovered, stopped, deleted] {
        assert!(!w.exists(id).await, "the account's tokens are gone");
    }
    assert_eq!(w.reason(others).await, None, "another user is untouched");
}

/// Whichever commits second sees the other: no order leaves a live token.
#[tokio::test]
#[ignore = "requires owned PostgreSQL LOGIN roles"]
async fn a_token_never_outlives_a_concurrent_password_change() {
    let w = World::new().await;
    let password = StoredPassword {
        phc: "fixture-only-phc-never-an-actual-credential".into(),
        pepper_kid: 1,
    };
    for _ in 0..10 {
        let member = Person {
            digest: RawToken::generate().unwrap().session_digest(),
            ..w.member.clone()
        };
        sign_in(&w.db, &member).await;
        let next = NewSession {
            digest: RawToken::generate().unwrap().session_digest(),
            device_label: "Fixture".into(),
        };
        let (created, changed) = tokio::join!(
            w.create(&member, w.org),
            w.auth.change_password(
                &member.digest,
                &password,
                &next,
                [0; 32],
                metrilark_storage::auth::GoogleLink::Remove
            )
        );
        changed.expect("password change");
        assert!(matches!(created, Ok(_) | Err(TenancyError::Unauthorized)));
        let live: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM public.api_read_token WHERE user_id=$1 AND revoked_at IS NULL",
        )
        .bind(member.id)
        .fetch_one(&w.db)
        .await
        .unwrap();
        assert_eq!(live, 0);
    }
}

#[tokio::test]
#[ignore = "requires owned PostgreSQL LOGIN roles"]
async fn use_is_recorded_hourly_and_the_janitor_keeps_30_days() {
    let w = World::new().await;
    let created = w.create(&w.member, w.org).await.unwrap();
    let id = created.token.id;
    let used =
        || async { w.tenancy.read_tokens(w.org, w.member.id).await.unwrap()[0].last_used_at };
    let record = || async {
        let token = w.find(&created.secret).await.expect("live");
        w.tenancy.record_read_token_use(&token).await.expect("use");
    };
    record().await;
    let first = used().await.expect("recorded");
    record().await;
    assert_eq!(used().await, Some(first), "not again within the hour");
    w.set(id, "last_used_at=now()-interval '61 minutes'").await;
    record().await;
    assert!(used().await.unwrap() >= first);

    let old = w.create(&w.member, w.org).await.unwrap().token.id;
    w.set(old, "created_at=now()-interval '60 days',revoked_at=now()-interval '31 days',revoke_reason='user'").await;
    let recent = w.create(&w.member, w.org).await.unwrap().token.id;
    w.set(
        recent,
        "revoked_at=now()-interval '29 days',revoke_reason='user'",
    )
    .await;
    let counts = PgJanitor::new(&settings("cp_janitor"))
        .expect("janitor")
        .run_now_for_test()
        .await
        .expect("janitor run");
    assert!(counts.read_tokens >= 1);
    assert!(!w.exists(old).await);
    assert!(w.exists(recent).await && w.exists(id).await);
}

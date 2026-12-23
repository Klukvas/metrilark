//! 1-06 C on real PostgreSQL LOGIN roles, with an isolated database fixture.
#![cfg(feature = "test-hooks")]
use metrilark_control::{
    authz::{Role, rule_for},
    plan::StubPlan,
};
use metrilark_core::config::PostgresSettings;
use metrilark_identity::{RawToken, SecretString, SessionDigest, SessionKeys};
use metrilark_storage::{
    auth::PgAuth,
    lifecycle_copy::{CopyError, LifecycleCopy, PutFuture},
    projects::{PgProjects, ProjectError, ProjectInput},
    tenancy::Requested,
};
use sqlx::PgPool;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

fn config() -> PostgresSettings {
    PostgresSettings {
        host: "127.0.0.1".into(),
        port: std::env::var("METRILARK_AUTH_TEST_PG_PORT")
            .expect("owned PG port")
            .parse()
            .expect("port"),
        user: "cp_api".into(),
        database: std::env::var("METRILARK_AUTH_TEST_PG_DATABASE").unwrap_or("metrilark".into()),
        max_connections: 8,
        acquire_timeout_ms: 5000,
        password: Some("owned-fixture-only".into()),
        password_file: None,
    }
}
fn keys() -> Arc<SessionKeys> {
    Arc::new(
        SessionKeys::new(
            1,
            SecretString::from("fixture-master-key-00000000000000000000"),
            None,
            SecretString::from("fixture-suppression-key-000000000000000"),
        )
        .expect("keys"),
    )
}
pub(super) struct Person {
    pub(super) id: Uuid,
    pub(super) digest: SessionDigest,
}
pub(super) struct World {
    pub(super) db: PgPool,
    pub(super) api: PgPool,
    pub(super) projects: PgProjects,
}
impl World {
    pub(super) async fn new() -> Self {
        let settings = config();
        let connect = |role| {
            format!(
                "postgres://{role}@127.0.0.1:{}/{}",
                settings.port, settings.database
            )
        };
        Self {
            db: PgPool::connect(&connect("postgres"))
                .await
                .expect("owner pool"),
            api: PgPool::connect(&connect("cp_api"))
                .await
                .expect("real cp_api pool"),
            projects: PgAuth::new(&settings)
                .expect("auth")
                .projects()
                .with_deletion_notifications(keys()),
        }
    }
    pub(super) async fn person(&self) -> Person {
        let token = RawToken::generate().expect("token");
        let email = format!("deletion-{}@example.test", Uuid::new_v4());
        let id=sqlx::query_scalar("INSERT INTO public.user(email,email_canonical,name) VALUES ($1,$1,'Deletion actor') RETURNING id").bind(email).fetch_one(&self.db).await.expect("person");
        let digest = token.session_digest();
        sqlx::query("INSERT INTO public.auth_session(id_hash,user_id,idle_expires_at,absolute_expires_at,reauth_at,amr,device_label) VALUES ($1,$2,now()+interval '1 day',now()+interval '2 days',now(),ARRAY['password'],'Fixture')").bind(digest.as_bytes().as_slice()).bind(id).execute(&self.db).await.expect("session");
        Person { id, digest }
    }
    pub(super) async fn org(&self, owner: &Person) -> Uuid {
        let mut tx = self.db.begin().await.expect("tx");
        let id=sqlx::query_scalar("INSERT INTO public.organization(name,created_by,trial_eligible) VALUES ('Deletion organization',$1,true) RETURNING id").bind(owner.id).fetch_one(&mut *tx).await.expect("org");
        sqlx::query(
            "INSERT INTO public.membership(organization_id,user_id,role) VALUES ($1,$2,'owner')",
        )
        .bind(id)
        .bind(owner.id)
        .execute(&mut *tx)
        .await
        .expect("owner membership");
        tx.commit().await.expect("owner");
        id
    }
    pub(super) async fn join(&self, org: Uuid, person: &Person, role: Role) {
        sqlx::query(
            "INSERT INTO public.membership(organization_id,user_id,role) VALUES ($1,$2,$3)",
        )
        .bind(org)
        .bind(person.id)
        .bind(role.as_str())
        .execute(&self.db)
        .await
        .expect("member");
    }
    pub(super) async fn project(&self, owner: &Person, org: Uuid) -> Uuid {
        self.projects
            .create_project(
                &owner.digest,
                rule_for("createProject").expect("rule"),
                org,
                &ProjectInput {
                    name: "Deletion project".into(),
                    timezone: "UTC".into(),
                    domains: vec![],
                },
                &StubPlan,
            )
            .await
            .expect("project")
            .id
    }
    pub(super) async fn request(
        &self,
        who: &Person,
        org: Uuid,
        project: Uuid,
    ) -> Result<(metrilark_storage::projects::ProjectDeletionView, Requested), ProjectError> {
        self.projects
            .request_project_deletion(
                &who.digest,
                rule_for("requestProjectDeletion").expect("rule"),
                org,
                project,
            )
            .await
    }
    pub(super) async fn get(
        &self,
        who: &Person,
        org: Uuid,
        project: Uuid,
    ) -> Result<metrilark_storage::projects::ProjectDeletionView, ProjectError> {
        self.projects
            .project_deletion(
                &who.digest,
                rule_for("getProjectDeletion").expect("rule"),
                org,
                project,
            )
            .await
    }
    pub(super) async fn cancel(
        &self,
        who: &Person,
        org: Uuid,
        project: Uuid,
        copy: &FakeCopy,
    ) -> Result<metrilark_storage::projects::ProjectDeletionView, ProjectError> {
        self.projects
            .cancel_project_deletion(
                &who.digest,
                rule_for("cancelProjectDeletion").expect("rule"),
                org,
                project,
                Arc::new(copy.clone()),
            )
            .await
    }
    pub(super) async fn property(
        &self,
        who: &Person,
        org: Uuid,
        project: Uuid,
        keys: &[String],
    ) -> Result<metrilark_storage::projects::PropertyDeletionView, ProjectError> {
        self.projects
            .request_property_deletion(
                &who.digest,
                rule_for("requestPropertyDeletion").expect("rule"),
                org,
                project,
                keys,
            )
            .await
    }
    pub(super) async fn get_property(
        &self,
        who: &Person,
        org: Uuid,
        project: Uuid,
        job: Uuid,
    ) -> Result<metrilark_storage::projects::PropertyDeletionView, ProjectError> {
        self.projects
            .property_deletion(
                &who.digest,
                rule_for("getPropertyDeletion").expect("rule"),
                org,
                project,
                job,
            )
            .await
    }
    pub(super) async fn stale(&self, person: &Person) {
        sqlx::query("UPDATE public.auth_session SET reauth_at=to_timestamp(0) WHERE user_id=$1")
            .bind(person.id)
            .execute(&self.db)
            .await
            .expect("stale");
    }
    pub(super) async fn scalar<T>(&self, query: &'static str, id: Uuid) -> T
    where
        T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin,
    {
        sqlx::query_scalar(query)
            .bind(id)
            .fetch_one(&self.db)
            .await
            .expect("scalar")
    }
}
#[derive(Debug, Clone, Default)]
pub(super) struct FakeCopy {
    pub(super) objects: Arc<Mutex<Vec<(String, serde_json::Value)>>>,
    pub(super) fail: Option<CopyError>,
    pub(super) delay: Option<std::time::Duration>,
}
impl LifecycleCopy for FakeCopy {
    fn put<'a>(&'a self, key: &'a str, body: Vec<u8>) -> PutFuture<'a> {
        Box::pin(async move {
            if let Some(delay) = self.delay {
                tokio::time::sleep(delay).await;
            }
            if let Some(error) = self.fail {
                return Err(error);
            }
            self.objects
                .lock()
                .expect("lock")
                .push((key.into(), serde_json::from_slice(&body).expect("body")));
            Ok(())
        })
    }
}

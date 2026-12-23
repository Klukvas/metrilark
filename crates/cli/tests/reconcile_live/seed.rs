//! A control plane restored from before a fence: an active project with a
//! live backend key, written by the fixture's superuser and read back the
//! same way.

use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

fn variable(key: &str) -> Option<String> {
    std::env::var(format!("METRILARK__CONTROL_DB__{key}")).ok()
}

/// A pool under `role`; the fixture's roles get the superuser's password.
pub async fn pool_as(db: &PgPool, role: &str) -> PgPool {
    let password = variable("PASSWORD").expect("METRILARK__CONTROL_DB__PASSWORD");
    crate::fixture::set_login_password(role).await;
    let database: String = sqlx::query_scalar("SELECT current_database()::text")
        .fetch_one(db)
        .await
        .expect("database");
    let options = PgConnectOptions::new()
        .host(&variable("HOST").unwrap_or_else(|| "127.0.0.1".to_owned()))
        .port(variable("PORT").map_or(5432, |port| port.parse().expect("port")))
        .username(role)
        .password(&password)
        .database(&database);
    PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .expect("login pool")
}

pub struct Project {
    pub id: Uuid,
    pub organization: Uuid,
}

impl Project {
    pub async fn state(&self, db: &PgPool) -> String {
        sqlx::query_scalar("SELECT lifecycle_state FROM public.project WHERE id=$1")
            .bind(self.id)
            .fetch_one(db)
            .await
            .expect("project state")
    }

    pub async fn live_keys(&self, db: &PgPool) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM public.backend_key k JOIN public.environment e ON e.id=k.environment_id \
             WHERE e.project_id=$1 AND k.revoked_at IS NULL",
        )
        .bind(self.id)
        .fetch_one(db)
        .await
        .expect("live keys")
    }
}

/// An organization with its owner, one active project, one environment and
/// one backend key. The owner check runs at COMMIT.
pub async fn project(db: &PgPool) -> Project {
    let owner: Uuid = sqlx::query_scalar(
        "INSERT INTO public.user (email,email_canonical,name) VALUES ($1,$1,'Reconcile') RETURNING id",
    )
    .bind(format!("reconcile-{}@example.test", Uuid::new_v4().simple()))
    .fetch_one(db)
    .await
    .expect("user");
    let mut tx = db.begin().await.expect("seed tx");
    let organization: Uuid = sqlx::query_scalar(
        "INSERT INTO public.organization (name,created_by,trial_eligible) VALUES ('Reconcile',$1,true) RETURNING id",
    )
    .bind(owner)
    .fetch_one(&mut *tx)
    .await
    .expect("organization");
    sqlx::query(
        "INSERT INTO public.membership (organization_id,user_id,role) VALUES ($1,$2,'owner')",
    )
    .bind(organization)
    .bind(owner)
    .execute(&mut *tx)
    .await
    .expect("owner");
    tx.commit().await.expect("seed commit");
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO public.project (organization_id,name,timezone) VALUES ($1,'Site','UTC') RETURNING id",
    )
    .bind(organization)
    .fetch_one(db)
    .await
    .expect("project");
    sqlx::query(
        "WITH e AS (INSERT INTO public.environment (project_id,kind,hostname_filter_enabled) VALUES ($1,'production',true) RETURNING id) \
         INSERT INTO public.backend_key (environment_id,prefix,secret_hash,display_suffix) \
         SELECT id,'mlk_prod_sk_',public.gen_random_bytes(32),'abcd' FROM e",
    )
    .bind(id)
    .execute(db)
    .await
    .expect("environment and key");
    Project { id, organization }
}

/// Step 1 of the restore: the deletion runner stands.
pub async fn pause(db: &PgPool) {
    sqlx::query("INSERT INTO public.maintenance_pause (job,reason) VALUES ('deletion_runner','reconcile test')")
        .execute(db)
        .await
        .expect("pause");
}

pub async fn sequence(db: &PgPool, name: &str) -> i64 {
    sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT last_value FROM public.{name}"
    )))
    .fetch_one(db)
    .await
    .expect("sequence")
}

pub async fn count(db: &PgPool, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(db).await.expect(sql)
}

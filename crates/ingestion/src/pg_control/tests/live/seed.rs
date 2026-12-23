//! One tenant written as the superuser, the way the control-plane API would
//! leave it: an owner, an organization whose trial started at the previous
//! hour (its plan version comes from the trigger), a project with settings,
//! both environments, a public identifier and a backend key.
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

/// Valid by format and CRC, so the router accepts them too.
pub(super) const PUBLIC: &str = "mlk_prod_pk_00000000000000000000000000tsp03gg";
pub(super) const BACKEND: &str = "mlk_prod_sk_00000000000000000000000000000000000000000002CZclj";

#[derive(Clone, Copy, Debug)]
pub(super) struct Seed {
    pub(super) user: Uuid,
    pub(super) organization: Uuid,
    pub(super) project: Uuid,
    pub(super) production: Uuid,
    pub(super) public_id: Uuid,
    pub(super) backend_id: Uuid,
    pub(super) trial_started_at: DateTime<Utc>,
}

pub(super) async fn seed(admin: &PgPool, timezone: &str) -> Seed {
    let mut tx = admin.begin().await.expect("seed transaction");
    let user: Uuid =
        sqlx::query_scalar(r#"INSERT INTO public."user" (name) VALUES ('seed') RETURNING id"#)
            .fetch_one(&mut *tx)
            .await
            .expect("user");
    let (organization, trial_started_at) = organization(&mut tx, user).await;
    let project = project(&mut tx, organization, timezone).await;
    let production = environment(&mut tx, project, "production").await;
    environment(&mut tx, project, "staging").await;
    let public_id: Uuid = sqlx::query_scalar(
        "INSERT INTO public.public_identifier (environment_id, value) VALUES ($1, $2) RETURNING id",
    )
    .bind(production)
    .bind(PUBLIC)
    .fetch_one(&mut *tx)
    .await
    .expect("public identifier");
    let backend_id: Uuid = sqlx::query_scalar("INSERT INTO public.backend_key (environment_id, name, prefix, secret_hash, display_suffix, created_by) VALUES ($1, 'seed', 'mlk_prod_sk_', $2, 'Zclj', $3) RETURNING id")
        .bind(production)
        .bind(Sha256::digest(BACKEND.as_bytes()).to_vec())
        .bind(user)
        .fetch_one(&mut *tx)
        .await
        .expect("backend key");
    tx.commit().await.expect("seed commit");
    Seed {
        user,
        organization,
        project,
        production,
        public_id,
        backend_id,
        trial_started_at,
    }
}

/// The trial starts by an UPDATE, as the API starts it: the trigger that
/// writes plan version 1 fires on that change only.
async fn organization(tx: &mut Transaction<'_, Postgres>, user: Uuid) -> (Uuid, DateTime<Utc>) {
    let organization: Uuid = sqlx::query_scalar(
        "INSERT INTO public.organization (name, created_by, trial_eligible) VALUES ('seed', $1, true) RETURNING id",
    )
    .bind(user)
    .fetch_one(&mut **tx)
    .await
    .expect("organization");
    sqlx::query(
        "INSERT INTO public.membership (organization_id, user_id, role) VALUES ($1, $2, 'owner')",
    )
    .bind(organization)
    .bind(user)
    .execute(&mut **tx)
    .await
    .expect("owner");
    let started: DateTime<Utc> = sqlx::query_scalar("UPDATE public.organization SET trial_started_at = date_trunc('hour', now(), 'UTC') - interval '1 hour' WHERE id = $1 RETURNING trial_started_at")
        .bind(organization)
        .fetch_one(&mut **tx)
        .await
        .expect("trial start");
    (organization, started)
}

async fn project(tx: &mut Transaction<'_, Postgres>, organization: Uuid, timezone: &str) -> Uuid {
    let project: Uuid = sqlx::query_scalar(
        "INSERT INTO public.project (organization_id, name, timezone) VALUES ($1, 'seed', $2) RETURNING id",
    )
    .bind(organization)
    .bind(timezone)
    .fetch_one(&mut **tx)
    .await
    .expect("project");
    sqlx::query("INSERT INTO public.project_settings (project_id) VALUES ($1)")
        .bind(project)
        .execute(&mut **tx)
        .await
        .expect("project settings");
    project
}

async fn environment(tx: &mut Transaction<'_, Postgres>, project: Uuid, kind: &str) -> Uuid {
    sqlx::query_scalar("INSERT INTO public.environment (project_id, kind, hostname_filter_enabled) VALUES ($1, $2, false) RETURNING id")
        .bind(project)
        .bind(kind)
        .fetch_one(&mut **tx)
        .await
        .expect("environment")
}

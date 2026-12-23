//! Control-plane rows the verifying tests plant and read, as the admin.
use sqlx::PgPool;
use uuid::Uuid;

/// A child row `control_plane_purge` would remove (ADR-0007 п. 12).
pub async fn plant_domain(db: &PgPool, project: Uuid) {
    sqlx::query(
        "INSERT INTO public.project_domain (project_id,hostname) VALUES ($1,'zombie.example')",
    )
    .bind(project)
    .execute(db)
    .await
    .expect("domain");
}

pub async fn drop_domain(db: &PgPool, project: Uuid) {
    sqlx::query("DELETE FROM public.project_domain WHERE project_id=$1")
        .bind(project)
        .execute(db)
        .await
        .expect("domain gone");
}

pub async fn verification(db: &PgPool, job: Uuid) -> serde_json::Value {
    sqlx::query_scalar("SELECT verification FROM public.deletion_job WHERE id=$1")
        .bind(job)
        .fetch_one(db)
        .await
        .expect("verification")
}

/// Simulate a restore rewriting metadata on the surviving revoked key.
pub async fn backend_key_name(db: &PgPool, project: Uuid, name: Option<&str>) {
    let changed = sqlx::query(
        "UPDATE public.backend_key SET name=$2 WHERE environment_id IN
         (SELECT id FROM public.environment WHERE project_id=$1)",
    )
    .bind(project)
    .bind(name)
    .execute(db)
    .await
    .expect("backend key");
    assert_eq!(changed.rows_affected(), 1);
}

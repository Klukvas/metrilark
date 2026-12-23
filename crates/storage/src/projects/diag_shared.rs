//! Shared CP helpers for diagnostic token issuance and getDiagnostics (3-06).
//! One catalog path each so identical pause/now SQL is not duplicated (S5 m2).
use super::ProjectError;
use crate::auth::transaction::Tx;
use chrono::{DateTime, Utc};

pub(crate) async fn reports_paused(tx: &mut Tx<'_>) -> Result<bool, ProjectError> {
    let pause = sqlx::query!(
        "/*cp:projects_diag_reports_pause*/ SELECT job FROM public.maintenance_pause WHERE job IN ('reports','all')"
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(ProjectError::db)?;
    Ok(!pause.is_empty())
}

pub(crate) async fn server_now(tx: &mut Tx<'_>) -> Result<DateTime<Utc>, ProjectError> {
    sqlx::query!("/*cp:projects_diag_server_now*/ SELECT now() AS server_now")
        .fetch_one(&mut **tx)
        .await
        .map_err(ProjectError::db)?
        .server_now
        .ok_or(ProjectError::Unavailable)
}

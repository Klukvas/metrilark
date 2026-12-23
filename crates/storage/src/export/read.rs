//! `listExports` and `getExport`: a job is seen only by its creator, so the
//! creator is part of every lookup — a colleague's job reads as missing.
use super::{ExportError, ExportView, PgExports};
use crate::auth::transaction::Tx;
use crate::projects::{ProjectError, guard};
use chrono::{DateTime, Utc};
use metrilark_control::authz::Rule;
use metrilark_identity::SessionDigest;
use uuid::Uuid;

/// The same nine columns in every lookup, in `SELECT` order; each `query!`
/// row has its own type, so the sites hand them over as one tuple.
type Columns = (
    Uuid,
    Uuid,
    String,
    serde_json::Value,
    Option<i64>,
    Option<String>,
    DateTime<Utc>,
    Option<DateTime<Utc>>,
    Option<DateTime<Utc>>,
);

fn view(columns: Columns) -> ExportView {
    let (
        id,
        project_id,
        state,
        request,
        plaintext_size,
        error_code,
        created_at,
        finished_at,
        expires_at,
    ) = columns;
    ExportView {
        id,
        project_id,
        state,
        request,
        plaintext_size,
        error_code,
        created_at,
        finished_at,
        expires_at,
    }
}

impl PgExports {
    /// The caller's jobs in the organization, newest first, ids below
    /// `before` (keyset by id: ids are time-ordered UUIDv7).
    pub async fn list_exports(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        organization: Uuid,
        before: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<ExportView>, ExportError> {
        let mut tx = guard::begin_read(&self.pool).await?;
        let caller = guard::enter_read(&mut tx, digest, rule, organization)
            .await?
            .caller;
        let before = before.unwrap_or(Uuid::max());
        let rows=sqlx::query!("/*cp:export_list*/ SELECT id,project_id,state,request,plaintext_size,error_code,created_at,finished_at,expires_at FROM public.export WHERE organization_id=$1 AND requested_by=$2 AND id<$3 ORDER BY id DESC LIMIT $4",organization,caller,before,limit).fetch_all(&mut *tx).await.map_err(ProjectError::db)?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(rows
            .into_iter()
            .map(|row| {
                view((
                    row.id,
                    row.project_id,
                    row.state,
                    row.request,
                    row.plaintext_size,
                    row.error_code,
                    row.created_at,
                    row.finished_at,
                    row.expires_at,
                ))
            })
            .collect())
    }

    /// One of the caller's jobs; anyone else's, or none, is `NotFound`.
    pub async fn get_export(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        organization: Uuid,
        export: Uuid,
    ) -> Result<ExportView, ExportError> {
        let mut tx = guard::begin_read(&self.pool).await?;
        let caller = guard::enter_read(&mut tx, digest, rule, organization)
            .await?
            .caller;
        let row=sqlx::query!("/*cp:export_get*/ SELECT id,project_id,state,request,plaintext_size,error_code,created_at,finished_at,expires_at FROM public.export WHERE id=$1 AND organization_id=$2 AND requested_by=$3",export,organization,caller).fetch_optional(&mut *tx).await.map_err(ProjectError::db)?.ok_or(ProjectError::NotFound)?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(view((
            row.id,
            row.project_id,
            row.state,
            row.request,
            row.plaintext_size,
            row.error_code,
            row.created_at,
            row.finished_at,
            row.expires_at,
        )))
    }
}

/// The caller's own job of the same project and canonical request that is
/// still `queued` or `running`: `createExport` answers with it again.
pub(super) async fn running_same(
    tx: &mut Tx<'_>,
    organization: Uuid,
    project: Uuid,
    caller: Uuid,
    request: &serde_json::Value,
) -> Result<Option<ExportView>, ProjectError> {
    let row=sqlx::query!("/*cp:export_running_same*/ SELECT id,project_id,state,request,plaintext_size,error_code,created_at,finished_at,expires_at FROM public.export WHERE organization_id=$1 AND project_id=$2 AND requested_by=$3 AND state IN ('queued','running') AND request=$4 ORDER BY id LIMIT 1",organization,project,caller,request).fetch_optional(&mut **tx).await.map_err(ProjectError::db)?;
    Ok(row.map(|row| {
        view((
            row.id,
            row.project_id,
            row.state,
            row.request,
            row.plaintext_size,
            row.error_code,
            row.created_at,
            row.finished_at,
            row.expires_at,
        ))
    }))
}

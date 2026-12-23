//! `downloadExport` (4-06 S12): the checks before a file is streamed, then
//! `export_open`, the only read of `export.enc_identity`. The order is the
//! contract's: session and admission, the caller's own job of the path's
//! organization (else 404), the project and the restore pause, readiness
//! (409), expiry and held keys (410), and only then the key. The function
//! repeats the checks that guard the key itself, so a race between them and
//! the call still ends in the same refusals. A response that sends the file
//! writes its `export.downloaded` audit entry with `record_download`.
use super::{ExportError, PgExports};
use crate::auth::transaction::Tx;
use crate::export_store::{ExportKey, ExportObjectKey};
use crate::projects::{ProjectError, diag_shared, guard};
use chrono::{DateTime, Utc};
use metrilark_control::authz::Rule;
use metrilark_identity::SessionDigest;
use serde_json::Value;
use sqlx::Error;
use uuid::Uuid;
use zeroize::Zeroizing;

/// The SQLSTATE of `export_open`'s refusals of a job that is not readable.
const NOT_READABLE: &str = "MLK05";
const NOT_READY: &str = "export_not_ready";
/// The SQLSTATE of `export_open`'s "no such job of this member".
const NO_JOB: &str = "P0002";

/// A ready export the caller may read: where its object is, both sizes the
/// job wrote with `ready`, and the key. No `Debug` of the key.
pub struct OpenedExport {
    pub id: Uuid,
    pub object: ExportObjectKey,
    /// The encrypted object's size (`export.size_bytes`).
    pub object_size: u64,
    /// The decrypted zip's size (`export.plaintext_size`).
    pub plaintext_size: u64,
    pub finished_at: DateTime<Utc>,
    pub key: ExportKey,
}

impl std::fmt::Debug for OpenedExport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenedExport")
            .field("id", &self.id)
            .field("plaintext_size", &self.plaintext_size)
            .finish_non_exhaustive()
    }
}

/// What the job wrote with `ready`, before the key is read.
struct ReadyRow {
    object_key: String,
    object_size: u64,
    plaintext_size: u64,
    finished_at: DateTime<Utc>,
}

impl PgExports {
    /// Opens the caller's export `export` of `organization` for download.
    pub async fn open_export(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        organization: Uuid,
        export: Uuid,
    ) -> Result<OpenedExport, ExportError> {
        // Not READ ONLY: `export_open` takes FOR SHARE of the row.
        let mut tx = self.pool.begin().await.map_err(ProjectError::db)?;
        let caller = guard::enter_read(&mut tx, digest, rule, organization)
            .await?
            .caller;
        let row=sqlx::query!("/*cp:export_download*/ SELECT project_id,state,object_key,size_bytes,plaintext_size,request,finished_at,expires_at,now() AS server_now FROM public.export WHERE id=$1 AND organization_id=$2 AND requested_by=$3",export,organization,caller).fetch_optional(&mut *tx).await.map_err(ProjectError::db)?.ok_or(ProjectError::NotFound)?;
        guard::project_read(&mut tx, organization, row.project_id).await?;
        if diag_shared::reports_paused(&mut tx).await? {
            return Err(ProjectError::ReportsRestoring.into());
        }
        match row.state.as_str() {
            "ready" => {}
            "expired" => return Err(ExportError::Expired),
            _ => return Err(ExportError::NotReady),
        }
        let now = row.server_now.ok_or(ProjectError::Unavailable)?;
        if row.expires_at.is_none_or(|expires| expires <= now)
            || held(&mut tx, row.project_id, &row.request).await?
        {
            return Err(ExportError::Expired);
        }
        let ready = ReadyRow {
            object_key: row.object_key.ok_or(ExportError::Damaged)?,
            object_size: size(row.size_bytes)?,
            plaintext_size: size(row.plaintext_size)?,
            finished_at: row.finished_at.ok_or(ExportError::Damaged)?,
        };
        let identity = sqlx::query!(
            "/*cp:export_open*/ SELECT public.export_open($1,$2) AS identity",
            export,
            caller
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(refusal)?
        .identity
        .map(Zeroizing::new)
        .ok_or(ExportError::Expired)?;
        tx.commit().await.map_err(ProjectError::db)?;
        let object = ExportObjectKey::new(organization, row.project_id, export);
        if object.as_str() != ready.object_key {
            return Err(ExportError::Damaged);
        }
        Ok(OpenedExport {
            id: export,
            object,
            object_size: ready.object_size,
            plaintext_size: ready.plaintext_size,
            finished_at: ready.finished_at,
            key: ExportKey::from_stored(&identity).map_err(|_| ExportError::Damaged)?,
        })
    }

    /// The `export.downloaded` entry of one 200 or 206 (ADR-0003 п. 14): the
    /// only business write of a GET besides the session's `last_seen_at`.
    /// No details: the entry names the export, never what it holds.
    pub async fn record_download(
        &self,
        organization: Uuid,
        caller: Uuid,
        export: Uuid,
    ) -> Result<(), ExportError> {
        sqlx::query!("/*cp:export_downloaded_audit*/ INSERT INTO public.audit_event (organization_id,actor_kind,actor_user_id,action,target_type,target_id) VALUES ($1,'user',$2,'export.downloaded','export',$3)",organization,caller,export).execute(&self.pool).await.map_err(ProjectError::db)?;
        Ok(())
    }
}

fn size(value: Option<i64>) -> Result<u64, ExportError> {
    value
        .and_then(|value| u64::try_from(value).ok())
        .ok_or(ExportError::Damaged)
}

/// An open hold of a property key of the project that the export touches:
/// a breakdowns dataset, or a `prop:<key>` filter — the predicate of
/// `export_open` and of the property key purge.
async fn held(tx: &mut Tx<'_>, project: Uuid, request: &Value) -> Result<bool, ProjectError> {
    let rows = sqlx::query!(
        "/*cp:export_download_held_keys*/ SELECT key_name FROM public.registry_hold WHERE kind='property_key' AND project_id=$1 AND confirmed_at IS NULL AND voided_at IS NULL",
        project
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(ProjectError::db)?;
    Ok(rows
        .iter()
        .filter_map(|row| row.key_name.as_deref())
        .any(|key| touches(request, key)))
}

fn touches(request: &Value, key: &str) -> bool {
    let strings = |field: &str| {
        request
            .get(field)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    strings("datasets")
        .iter()
        .any(|dataset| dataset == "breakdowns")
        || strings("filters").iter().any(|filter| {
            let mut parts = filter.split(':');
            parts.next() == Some("prop") && parts.next().unwrap_or_default() == key
        })
}

/// `export_open` refuses with the same answers as the checks before it.
fn refusal(error: Error) -> ExportError {
    if let Error::Database(ref database) = error {
        match database.code().as_deref() {
            Some(NO_JOB) => return ProjectError::NotFound.into(),
            Some(NOT_READABLE) if database.message() == NOT_READY => {
                return ExportError::NotReady;
            }
            Some(NOT_READABLE) => return ExportError::Expired,
            _ => {}
        }
    }
    ProjectError::db(error).into()
}

#[cfg(test)]
mod tests {
    use super::touches;
    use serde_json::json;

    #[test]
    fn a_hold_touches_breakdowns_and_its_own_prop_filter() {
        let breakdowns = json!({"datasets": ["overview", "breakdowns"], "filters": []});
        assert!(touches(&breakdowns, "plan"));
        let filtered = json!({"datasets": ["overview"], "filters": ["prop:plan:pro", "path:/"]});
        assert!(touches(&filtered, "plan"));
        assert!(!touches(&filtered, "tier"));
        let other = json!({"datasets": ["overview", "goals"], "filters": ["path:/prop:plan"]});
        assert!(!touches(&other, "plan"));
        assert!(!touches(&json!({}), "plan"));
    }
}

//! The control-plane side of `deleting.verifying` (ADR-0007 п. 12): the
//! child rows `control_plane_purge` removes, the entity's projects and
//! environments for the other checks, the exports of a key job's project,
//! and the previous verdict, so a second finding pages.
use super::RunnerDbError;
use uuid::Uuid;

/// A table of the п. 12 list, read by `project_id` or `organization_id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CpTable {
    ProjectDomain,
    Goal,
    Funnel,
    PropertyKeyRegistry,
    ProjectSettings,
    FrozenDayDigest,
    DataGaps,
    DiagnosticToken,
    ProjectExport,
    SdkVersionSeen,
    IngestOutcomeHourly,
    IngestLast,
    EventNameRegistry,
    Membership,
    Invitation,
    OrganizationExport,
    QuotaState,
    QuotaStateProject,
    QuotaNotice,
    QuotaWindowClose,
}

impl CpTable {
    /// Read by the projects' ids.
    pub const PROJECT: [CpTable; 13] = [
        CpTable::ProjectDomain,
        CpTable::Goal,
        CpTable::Funnel,
        CpTable::PropertyKeyRegistry,
        CpTable::ProjectSettings,
        CpTable::FrozenDayDigest,
        CpTable::DataGaps,
        CpTable::DiagnosticToken,
        CpTable::ProjectExport,
        CpTable::SdkVersionSeen,
        CpTable::IngestOutcomeHourly,
        CpTable::IngestLast,
        CpTable::EventNameRegistry,
    ];
    /// Read by the organization's id, for an organization job only:
    /// `quota_state` of a deleted project lives until its window ends.
    pub const ORGANIZATION: [CpTable; 7] = [
        CpTable::Membership,
        CpTable::Invitation,
        CpTable::OrganizationExport,
        CpTable::QuotaState,
        CpTable::QuotaStateProject,
        CpTable::QuotaNotice,
        CpTable::QuotaWindowClose,
    ];

    pub fn name(self) -> &'static str {
        match self {
            CpTable::ProjectDomain => "project_domain",
            CpTable::Goal => "goal",
            CpTable::Funnel => "funnel",
            CpTable::PropertyKeyRegistry => "property_key_registry",
            CpTable::ProjectSettings => "project_settings",
            CpTable::FrozenDayDigest => "frozen_day_digest",
            CpTable::DataGaps => "data_gaps",
            CpTable::DiagnosticToken => "diagnostic_token",
            CpTable::ProjectExport | CpTable::OrganizationExport => "export",
            CpTable::SdkVersionSeen => "sdk_version_seen",
            CpTable::IngestOutcomeHourly => "ingest_outcome_hourly",
            CpTable::IngestLast => "ingest_last",
            CpTable::EventNameRegistry => "event_name_registry",
            CpTable::Membership => "membership",
            CpTable::Invitation => "invitation",
            CpTable::QuotaState => "quota_state",
            CpTable::QuotaStateProject => "quota_state_project",
            CpTable::QuotaNotice => "quota_notice",
            CpTable::QuotaWindowClose => "quota_window_close",
        }
    }
}

/// Whether any row of `ids` is left in `table`.
#[rustfmt::skip]
pub async fn has_rows(pool: &sqlx::PgPool, table: CpTable, ids: &[Uuid]) -> Result<bool, RunnerDbError> {
    let found = match table {
        CpTable::ProjectDomain => sqlx::query!("/*cp:runner_verify_project_domain*/ SELECT project_id FROM public.project_domain WHERE project_id=ANY($1) LIMIT 1",ids).fetch_optional(pool).await.map(|row| row.is_some()),
        CpTable::Goal => sqlx::query!("/*cp:runner_verify_goal*/ SELECT project_id FROM public.goal WHERE project_id=ANY($1) LIMIT 1",ids).fetch_optional(pool).await.map(|row| row.is_some()),
        CpTable::Funnel => sqlx::query!("/*cp:runner_verify_funnel*/ SELECT project_id FROM public.funnel WHERE project_id=ANY($1) LIMIT 1",ids).fetch_optional(pool).await.map(|row| row.is_some()),
        CpTable::PropertyKeyRegistry => sqlx::query!("/*cp:runner_verify_property_key_registry*/ SELECT project_id FROM public.property_key_registry WHERE project_id=ANY($1) LIMIT 1",ids).fetch_optional(pool).await.map(|row| row.is_some()),
        CpTable::ProjectSettings => sqlx::query!("/*cp:runner_verify_project_settings*/ SELECT project_id FROM public.project_settings WHERE project_id=ANY($1) LIMIT 1",ids).fetch_optional(pool).await.map(|row| row.is_some()),
        CpTable::FrozenDayDigest => sqlx::query!("/*cp:runner_verify_frozen_day_digest*/ SELECT project_id FROM public.frozen_day_digest WHERE project_id=ANY($1) LIMIT 1",ids).fetch_optional(pool).await.map(|row| row.is_some()),
        CpTable::DataGaps => sqlx::query!("/*cp:runner_verify_data_gaps*/ SELECT project_id FROM public.data_gaps WHERE project_id=ANY($1) LIMIT 1",ids).fetch_optional(pool).await.map(|row| row.is_some()),
        CpTable::DiagnosticToken => sqlx::query!("/*cp:runner_verify_diagnostic_token*/ SELECT project_id FROM public.diagnostic_token WHERE project_id=ANY($1) LIMIT 1",ids).fetch_optional(pool).await.map(|row| row.is_some()),
        CpTable::ProjectExport => sqlx::query!("/*cp:runner_verify_project_export*/ SELECT id FROM public.export WHERE project_id=ANY($1) LIMIT 1",ids).fetch_optional(pool).await.map(|row| row.is_some()),
        CpTable::SdkVersionSeen => sqlx::query!("/*cp:runner_verify_sdk_version_seen*/ SELECT project_id FROM public.sdk_version_seen WHERE project_id=ANY($1) LIMIT 1",ids).fetch_optional(pool).await.map(|row| row.is_some()),
        CpTable::IngestOutcomeHourly => sqlx::query!("/*cp:runner_verify_ingest_outcome_hourly*/ SELECT project_id FROM public.ingest_outcome_hourly WHERE project_id=ANY($1) LIMIT 1",ids).fetch_optional(pool).await.map(|row| row.is_some()),
        CpTable::IngestLast => sqlx::query!("/*cp:runner_verify_ingest_last*/ SELECT project_id FROM public.ingest_last WHERE project_id=ANY($1) LIMIT 1",ids).fetch_optional(pool).await.map(|row| row.is_some()),
        CpTable::EventNameRegistry => sqlx::query!("/*cp:runner_verify_event_name_registry*/ SELECT project_id FROM public.event_name_registry WHERE project_id=ANY($1) LIMIT 1",ids).fetch_optional(pool).await.map(|row| row.is_some()),
        CpTable::Membership => sqlx::query!("/*cp:runner_verify_membership*/ SELECT organization_id FROM public.membership WHERE organization_id=ANY($1) LIMIT 1",ids).fetch_optional(pool).await.map(|row| row.is_some()),
        CpTable::Invitation => sqlx::query!("/*cp:runner_verify_invitation*/ SELECT id FROM public.invitation WHERE organization_id=ANY($1) LIMIT 1",ids).fetch_optional(pool).await.map(|row| row.is_some()),
        CpTable::OrganizationExport => sqlx::query!("/*cp:runner_verify_organization_export*/ SELECT id FROM public.export WHERE organization_id=ANY($1) LIMIT 1",ids).fetch_optional(pool).await.map(|row| row.is_some()),
        CpTable::QuotaState => sqlx::query!("/*cp:runner_verify_quota_state*/ SELECT organization_id FROM public.quota_state WHERE organization_id=ANY($1) LIMIT 1",ids).fetch_optional(pool).await.map(|row| row.is_some()),
        CpTable::QuotaStateProject => sqlx::query!("/*cp:runner_verify_quota_state_project*/ SELECT organization_id FROM public.quota_state_project WHERE organization_id=ANY($1) LIMIT 1",ids).fetch_optional(pool).await.map(|row| row.is_some()),
        CpTable::QuotaNotice => sqlx::query!("/*cp:runner_verify_quota_notice*/ SELECT organization_id FROM public.quota_notice WHERE organization_id=ANY($1) LIMIT 1",ids).fetch_optional(pool).await.map(|row| row.is_some()),
        CpTable::QuotaWindowClose => sqlx::query!("/*cp:runner_verify_quota_window_close*/ SELECT organization_id FROM public.quota_window_close WHERE organization_id=ANY($1) LIMIT 1",ids).fetch_optional(pool).await.map(|row| row.is_some()),
    };
    found.map_err(RunnerDbError::Database)
}

/// The organization's projects, deleted ones included (they stay as tombstones).
pub async fn organization_projects(
    pool: &sqlx::PgPool,
    organization: Uuid,
) -> Result<Vec<Uuid>, RunnerDbError> {
    let rows = sqlx::query!(
        "/*cp:runner_verify_projects*/ SELECT id FROM public.project WHERE organization_id=$1",
        organization
    )
    .fetch_all(pool)
    .await
    .map_err(RunnerDbError::Database)?;
    Ok(rows.into_iter().map(|row| row.id).collect())
}

/// The projects' environments: the journal's key tables are read by them.
pub async fn environments(
    pool: &sqlx::PgPool,
    projects: &[Uuid],
) -> Result<Vec<Uuid>, RunnerDbError> {
    let rows = sqlx::query!("/*cp:runner_verify_environments*/ SELECT id FROM public.environment WHERE project_id=ANY($1)",projects).fetch_all(pool).await.map_err(RunnerDbError::Database)?;
    Ok(rows.into_iter().map(|row| row.id).collect())
}

/// An export of a key job's project: its state and request, never its key.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectExport {
    pub id: Uuid,
    pub state: String,
    pub request: serde_json::Value,
}

pub async fn project_exports(
    pool: &sqlx::PgPool,
    project: Uuid,
) -> Result<Vec<ProjectExport>, RunnerDbError> {
    let rows = sqlx::query!("/*cp:runner_verify_exports*/ SELECT id,state,request FROM public.export WHERE project_id=$1",project).fetch_all(pool).await.map_err(RunnerDbError::Database)?;
    Ok(rows
        .into_iter()
        .map(|row| ProjectExport {
            id: row.id,
            state: row.state,
            request: row.request,
        })
        .collect())
}

/// The database derives the entire scope from an open verification job.
/// Only the cleanliness bit leaves the definer function.
pub async fn backend_key_metadata_cleared(
    pool: &sqlx::PgPool,
    job: Uuid,
) -> Result<bool, RunnerDbError> {
    sqlx::query!(
        "/*cp:runner_verify_backend_metadata*/ SELECT public.backend_key_metadata_cleared($1) AS cleared",
        job
    )
    .fetch_one(pool)
    .await
    .map_err(RunnerDbError::Database)?
    .cleared
    .ok_or(RunnerDbError::UnknownValue)
}

/// What the last verification wrote: a finding carries `"found"`.
pub async fn last_verification(
    pool: &sqlx::PgPool,
    job: Uuid,
) -> Result<Option<serde_json::Value>, RunnerDbError> {
    let row = sqlx::query!(
        "/*cp:runner_verify_last*/ SELECT verification FROM public.deletion_job WHERE id=$1",
        job
    )
    .fetch_optional(pool)
    .await
    .map_err(RunnerDbError::Database)?;
    Ok(row.and_then(|row| row.verification))
}

/// Affected IDs are also needed for in-flight uploads with no object_key yet.
/// Only a presence bit crosses the database privilege boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyEvidence {
    pub affected: std::collections::BTreeSet<Uuid>,
    pub keys_left: usize,
}

/// The original fence is immutable. The runner must not use a rescheduled
/// purge_after, a later verification time or a caller-supplied time.
pub async fn key_evidence(
    pool: &sqlx::PgPool,
    job: Uuid,
    project: Uuid,
) -> Result<KeyEvidence, RunnerDbError> {
    let before = sqlx::query!(
        "/*cp:runner_verify_key_fence*/ SELECT fenced_at FROM public.deletion_job WHERE id=$1 AND project_id=$2 AND kind='property_keys' AND state IN ('deleting.purging','deleting.verifying')",
        job, project
    )
    .fetch_optional(pool)
    .await
    .map_err(RunnerDbError::Database)?
    .and_then(|row| row.fenced_at)
    .ok_or(RunnerDbError::UnknownValue)?;
    let rows = sqlx::query!(
        "/*cp:runner_verify_key_evidence*/ SELECT export_id,key_present FROM public.export_keys_left($1,$2)",
        project, before
    )
    .fetch_all(pool)
    .await
    .map_err(RunnerDbError::Database)?;
    let mut affected = std::collections::BTreeSet::new();
    let mut keys_left = 0;
    for row in rows {
        if !affected.insert(row.export_id.ok_or(RunnerDbError::UnknownValue)?) {
            return Err(RunnerDbError::UnknownValue);
        }
        keys_left += usize::from(row.key_present.ok_or(RunnerDbError::UnknownValue)?);
    }
    Ok(KeyEvidence {
        affected,
        keys_left,
    })
}

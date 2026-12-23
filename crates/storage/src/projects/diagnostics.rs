//! Control-plane reads for `getDiagnostics` (3-06 S5).
use super::{PgProjects, ProjectError, environments::environment_id, guard};
use crate::auth::transaction::Tx;
use chrono::{DateTime, Duration, Utc};
use metrilark_control::authz::Rule;
use metrilark_identity::SessionDigest;
use std::collections::BTreeMap;
use uuid::Uuid;

/// Token row visible to `cp_api` (never includes `token_hash`).
#[derive(Debug, Clone)]
pub struct DiagnosticTokenRow {
    pub source_class: String,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub replaced_at: Option<DateTime<Utc>>,
    pub last_outcome: Option<String>,
    pub last_attempt_at: Option<DateTime<Utc>>,
}

/// Hourly outcome bucket for one environment.
#[derive(Debug, Clone)]
pub struct OutcomeHourRow {
    pub hour_utc: DateTime<Utc>,
    pub outcome: String,
    pub events: i64,
}

/// `ingest_last` row.
#[derive(Debug, Clone)]
pub struct IngestLastRow {
    pub source_class: String,
    pub last_accepted_at: Option<DateTime<Utc>>,
}

/// SDK version seen + optional support end from `sdk_release`.
#[derive(Debug, Clone)]
pub struct SdkSeenStorageRow {
    pub source_class: String,
    pub sdk_name: String,
    pub major: i16,
    pub minor: i16,
    pub patch: i16,
    pub hours_seen: i32,
    pub last_seen_at: DateTime<Utc>,
    pub support_ends_at: Option<DateTime<Utc>>,
}

/// CP snapshot for one environment (CH counters loaded separately).
#[derive(Debug, Clone)]
pub struct DiagnosticsCpSnapshot {
    pub environment: String,
    pub environment_id: Uuid,
    pub generation: i64,
    pub ingest_outcome_flushed_at: Option<DateTime<Utc>>,
    pub tokens: Vec<DiagnosticTokenRow>,
    pub hourly: Vec<OutcomeHourRow>,
    pub last_rows: Vec<IngestLastRow>,
    pub sdk_seen: Vec<SdkSeenStorageRow>,
    pub server_now: DateTime<Utc>,
}

impl PgProjects {
    /// Read ingest outcome, tokens and SDK rows for diagnostics (no `token_hash`).
    pub async fn diagnostics_cp(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
        environment: &str,
    ) -> Result<DiagnosticsCpSnapshot, ProjectError> {
        let mut tx = guard::begin_read(&self.pool).await?;
        let auth = guard::enter_read(&mut tx, digest, rule, org).await?;
        let _ = guard::project_read(&mut tx, org, project).await?;
        auth.step_up(rule)?;
        if super::diag_shared::reports_paused(&mut tx).await? {
            return Err(ProjectError::ReportsRestoring);
        }
        let environment_id = environment_id(&mut tx, project, environment).await?;
        let generation = sqlx::query!(
            "/*cp:projects_diag_generation*/ SELECT generation FROM public.project WHERE id=$1 AND organization_id=$2",
            project,
            org
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(ProjectError::db)?
        .ok_or(ProjectError::NotFound)?
        .generation;
        let server_now = super::diag_shared::server_now(&mut tx).await?;
        let flushed_at = max_outcome_flush(&mut tx).await?;
        let tokens = load_tokens(&mut tx, project, environment_id).await?;
        let since_24h = server_now - Duration::hours(24);
        let hourly = load_hourly(&mut tx, project, environment_id, since_24h).await?;
        let last_rows = load_last(&mut tx, project, environment_id).await?;
        let sdk_seen = load_sdk_seen(
            &mut tx,
            project,
            environment_id,
            since_24h - Duration::days(29),
        )
        .await?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(DiagnosticsCpSnapshot {
            environment: environment.to_string(),
            environment_id,
            generation,
            ingest_outcome_flushed_at: flushed_at,
            tokens,
            hourly,
            last_rows,
            sdk_seen,
            server_now,
        })
    }
}

pub(super) async fn max_outcome_flush(
    tx: &mut Tx<'_>,
) -> Result<Option<DateTime<Utc>>, ProjectError> {
    let rows = sqlx::query!(
        "/*cp:projects_diag_outcome_flush*/ SELECT flushed_at FROM public.ingest_outcome_flush WHERE flushed_at<=now()"
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(ProjectError::db)?;
    Ok(rows.into_iter().map(|r| r.flushed_at).max())
}

async fn load_tokens(
    tx: &mut Tx<'_>,
    project: Uuid,
    environment: Uuid,
) -> Result<Vec<DiagnosticTokenRow>, ProjectError> {
    let rows = sqlx::query!(
        "/*cp:projects_diag_tokens*/ SELECT source_class,created_at,expires_at,replaced_at,last_outcome,last_attempt_at FROM public.diagnostic_token WHERE project_id=$1 AND environment_id=$2",
        project,
        environment
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(ProjectError::db)?;
    Ok(rows
        .into_iter()
        .map(|r| DiagnosticTokenRow {
            source_class: r.source_class,
            created_at: r.created_at,
            expires_at: r.expires_at,
            replaced_at: r.replaced_at,
            last_outcome: r.last_outcome,
            last_attempt_at: r.last_attempt_at,
        })
        .collect())
}

async fn load_hourly(
    tx: &mut Tx<'_>,
    project: Uuid,
    environment: Uuid,
    since: DateTime<Utc>,
) -> Result<Vec<OutcomeHourRow>, ProjectError> {
    let rows = sqlx::query!(
        "/*cp:projects_diag_hourly*/ SELECT hour_utc,outcome,events FROM public.ingest_outcome_hourly WHERE project_id=$1 AND environment_id=$2 AND hour_utc>$3",
        project,
        environment,
        since
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(ProjectError::db)?;
    Ok(rows
        .into_iter()
        .map(|r| OutcomeHourRow {
            hour_utc: r.hour_utc,
            outcome: r.outcome,
            events: r.events,
        })
        .collect())
}

async fn load_last(
    tx: &mut Tx<'_>,
    project: Uuid,
    environment: Uuid,
) -> Result<Vec<IngestLastRow>, ProjectError> {
    let rows = sqlx::query!(
        "/*cp:projects_diag_last*/ SELECT source_class,last_accepted_at FROM public.ingest_last WHERE project_id=$1 AND environment_id=$2",
        project,
        environment
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(ProjectError::db)?;
    Ok(rows
        .into_iter()
        .map(|r| IngestLastRow {
            source_class: r.source_class,
            last_accepted_at: r.last_accepted_at,
        })
        .collect())
}

async fn load_sdk_seen(
    tx: &mut Tx<'_>,
    project: Uuid,
    environment: Uuid,
    since: DateTime<Utc>,
) -> Result<Vec<SdkSeenStorageRow>, ProjectError> {
    let seen = sqlx::query!(
        "/*cp:projects_diag_sdk_seen*/ SELECT source_class,sdk_name,major,minor,patch,hours_seen,last_seen_at FROM public.sdk_version_seen WHERE project_id=$1 AND environment_id=$2 AND last_seen_at>$3",
        project,
        environment,
        since
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(ProjectError::db)?;
    let releases = sqlx::query!(
        "/*cp:projects_diag_sdk_release*/ SELECT sdk_name,major,minor,patch,support_ends_at FROM public.sdk_release WHERE sdk_name IN ('browser','node')"
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(ProjectError::db)?;
    let support: BTreeMap<(String, i16, i16, i16), Option<DateTime<Utc>>> = releases
        .into_iter()
        .map(|r| ((r.sdk_name, r.major, r.minor, r.patch), r.support_ends_at))
        .collect();
    Ok(seen
        .into_iter()
        .map(|r| {
            let key = (r.sdk_name.clone(), r.major, r.minor, r.patch);
            SdkSeenStorageRow {
                source_class: r.source_class,
                sdk_name: r.sdk_name,
                major: r.major,
                minor: r.minor,
                patch: r.patch,
                hours_seen: r.hours_seen,
                last_seen_at: r.last_seen_at,
                support_ends_at: support.get(&key).copied().flatten(),
            }
        })
        .collect())
}

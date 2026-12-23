//! Read-only report context: floors, gaps, hidden property keys, timezone history (3-04).

use super::{PgProjects, ProjectError, ReportReader, guard};
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_control::authz::Rule;
use uuid::Uuid;

/// Registry row for `listDimensions` merge (status + probable_identifier).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryKeyRow {
    pub key: String,
    pub status: String,
    pub probable_identifier: bool,
}

/// Floors, generation and timezone history inputs for report admission / CH scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectReportContext {
    pub agg_floor_date: Option<NaiveDate>,
    pub raw_floor_date: Option<NaiveDate>,
    pub generation: i64,
    pub first_analytic_date: Option<NaiveDate>,
    pub timezone: String,
    pub timezone_next: Option<String>,
    pub timezone_switch_at: Option<DateTime<Utc>>,
    pub timezone_floor_date: Option<NaiveDate>,
    pub timezone_floor_day_start: Option<DateTime<Utc>>,
}

/// One `data_gaps` row for the requested environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataGapRow {
    pub from_ts: DateTime<Utc>,
    pub to_ts: DateTime<Utc>,
    pub reason: String,
}

impl PgProjects {
    /// SELECT floors / generation / first_analytic_date / timezone history.
    ///
    /// Every report that reads ClickHouse starts here, so the restore pause
    /// (`reports` or `all`, ADR-0008 п. 14 until step 16) is checked in the
    /// same transaction: `ReportsRestoring`, the same check as diagnostics.
    pub async fn report_context<'r>(
        &self,
        reader: impl Into<ReportReader<'r>>,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
    ) -> Result<ProjectReportContext, ProjectError> {
        let mut tx = guard::begin_read(&self.pool).await?;
        guard::enter_report(&mut tx, reader.into(), rule, org, project).await?;
        if super::diag_shared::reports_paused(&mut tx).await? {
            return Err(ProjectError::ReportsRestoring);
        }
        let row = sqlx::query!(
            "/*cp:projects_report_floors*/ SELECT agg_floor_date, raw_floor_date, generation, first_analytic_date, timezone, timezone_next, timezone_switch_at, timezone_floor_date, timezone_floor_day_start FROM public.project WHERE id=$1 AND organization_id=$2 AND lifecycle_state<>'deleted'",
            project,
            org
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(ProjectError::db)?
        .ok_or(ProjectError::NotFound)?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(ProjectReportContext {
            agg_floor_date: row.agg_floor_date,
            raw_floor_date: row.raw_floor_date,
            generation: row.generation,
            first_analytic_date: row.first_analytic_date,
            // NULL only once purged (4-06 S19), which the filter excludes;
            // a live row without one is a broken invariant, not a report.
            timezone: row.timezone.ok_or(ProjectError::Unavailable)?,
            timezone_next: row.timezone_next,
            timezone_switch_at: row.timezone_switch_at,
            timezone_floor_date: row.timezone_floor_date,
            timezone_floor_day_start: row.timezone_floor_day_start,
        })
    }

    /// Environment UUID for `production` / `staging`.
    pub async fn environment_uuid<'r>(
        &self,
        reader: impl Into<ReportReader<'r>>,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
        kind: &str,
    ) -> Result<Uuid, ProjectError> {
        let mut tx = guard::begin_read(&self.pool).await?;
        guard::enter_report(&mut tx, reader.into(), rule, org, project).await?;
        let row = sqlx::query!(
            "/*cp:projects_report_environment*/ SELECT id FROM public.environment WHERE project_id=$1 AND kind=$2",
            project,
            kind
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(ProjectError::db)?
        .ok_or(ProjectError::NotFound)?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(row.id)
    }

    /// Gaps for one environment (own env only — caller passes env id).
    pub async fn data_gaps<'r>(
        &self,
        reader: impl Into<ReportReader<'r>>,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
        environment: Uuid,
    ) -> Result<Vec<DataGapRow>, ProjectError> {
        let mut tx = guard::begin_read(&self.pool).await?;
        guard::enter_report(&mut tx, reader.into(), rule, org, project).await?;
        let rows = sqlx::query!(
            "/*cp:projects_report_gaps*/ SELECT from_ts, to_ts, reason FROM public.data_gaps WHERE project_id=$1 AND environment_id=$2 ORDER BY from_ts, reason",
            project,
            environment
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(ProjectError::db)?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(rows
            .into_iter()
            .map(|r| DataGapRow {
                from_ts: r.from_ts,
                to_ts: r.to_ts,
                reason: r.reason,
            })
            .collect())
    }

    /// Gaps of one environment that can merge into a gap touching
    /// `[start, end]`: those touching the interval, then those touching the
    /// growing hull of what was read, until it stops growing. Merging is by
    /// touch within a reason, so every gap of a run that reaches the
    /// interval is read, and nothing far from it is.
    #[allow(clippy::too_many_arguments)]
    pub async fn data_gaps_around<'r>(
        &self,
        reader: impl Into<ReportReader<'r>>,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
        environment: Uuid,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Result<Vec<DataGapRow>, ProjectError> {
        let mut tx = guard::begin_read(&self.pool).await?;
        guard::enter_report(&mut tx, reader.into(), rule, org, project).await?;
        let (mut low, mut high) = (start, end);
        let rows = loop {
            let rows = sqlx::query!(
                "/*cp:projects_report_gaps_around*/ SELECT from_ts, to_ts, reason FROM public.data_gaps WHERE project_id=$1 AND environment_id=$2 AND from_ts<=$4 AND to_ts>=$3 ORDER BY from_ts, reason",
                project,
                environment,
                low,
                high
            )
            .fetch_all(&mut *tx)
            .await
            .map_err(ProjectError::db)?;
            let hull = rows.iter().fold((low, high), |(lo, hi), r| {
                (lo.min(r.from_ts), hi.max(r.to_ts))
            });
            if hull == (low, high) {
                break rows;
            }
            (low, high) = hull;
        };
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(rows
            .into_iter()
            .map(|r| DataGapRow {
                from_ts: r.from_ts,
                to_ts: r.to_ts,
                reason: r.reason,
            })
            .collect())
    }

    /// Keys hidden in query filters: registry `deleted` + open `property_key` holds.
    pub async fn hidden_property_keys<'r>(
        &self,
        reader: impl Into<ReportReader<'r>>,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
    ) -> Result<Vec<String>, ProjectError> {
        let mut tx = guard::begin_read(&self.pool).await?;
        guard::enter_report(&mut tx, reader.into(), rule, org, project).await?;
        let deleted = sqlx::query!(
            "/*cp:projects_report_deleted_keys*/ SELECT key FROM public.property_key_registry WHERE project_id=$1 AND status='deleted'",
            project
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(ProjectError::db)?;
        let held = sqlx::query!(
            "/*cp:projects_report_held_keys*/ SELECT key_name FROM public.registry_hold WHERE kind='property_key' AND project_id=$1 AND confirmed_at IS NULL AND voided_at IS NULL",
            project
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(ProjectError::db)?;
        tx.commit().await.map_err(ProjectError::db)?;
        let mut keys: Vec<String> = deleted.into_iter().map(|r| r.key).collect();
        for name in held.into_iter().filter_map(|r| r.key_name) {
            if !keys.iter().any(|k| k == &name) {
                keys.push(name);
            }
        }
        keys.sort();
        Ok(keys)
    }

    /// Registry property keys for `listDimensions` (status + probable_identifier).
    pub async fn registry_dimension_keys<'r>(
        &self,
        reader: impl Into<ReportReader<'r>>,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
    ) -> Result<Vec<RegistryKeyRow>, ProjectError> {
        let mut tx = guard::begin_read(&self.pool).await?;
        guard::enter_report(&mut tx, reader.into(), rule, org, project).await?;
        let rows = sqlx::query!(
            "/*cp:projects_report_registry_keys*/ SELECT key,status,probable_identifier FROM public.property_key_registry WHERE project_id=$1 ORDER BY key",
            project
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(ProjectError::db)?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(rows
            .into_iter()
            .map(|r| RegistryKeyRow {
                key: r.key,
                status: r.status,
                probable_identifier: r.probable_identifier,
            })
            .collect())
    }

    /// Lookup one registry key's filterability (cardinality / deny / probable id).
    pub async fn property_key_filter_state<'r>(
        &self,
        reader: impl Into<ReportReader<'r>>,
        rule: &Rule,
        org: Uuid,
        project: Uuid,
        key: &str,
    ) -> Result<Option<(String, bool)>, ProjectError> {
        let mut tx = guard::begin_read(&self.pool).await?;
        guard::enter_report(&mut tx, reader.into(), rule, org, project).await?;
        let row = sqlx::query!(
            "/*cp:projects_report_property_key_state*/ SELECT status,probable_identifier FROM public.property_key_registry WHERE project_id=$1 AND key=$2",
            project,
            key
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(ProjectError::db)?;
        tx.commit().await.map_err(ProjectError::db)?;
        Ok(row.map(|r| (r.status, r.probable_identifier)))
    }
}

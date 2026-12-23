//! Control-plane reads of `getPortfolioReport` (3-10 S7): the active
//! projects of an organization with what each report of them needs, in one
//! read-only transaction. A project in `deleting.*` is not in the portfolio
//! (metrics.md «Портфель»; its data is on the way out).

use super::{DataGapRow, PgProjects, ProjectError, diagnostics, guard};
use crate::auth::transaction::Tx;
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_control::authz::Rule;
use metrilark_identity::SessionDigest;
use serde_json::Value;
use std::collections::BTreeMap;
use uuid::Uuid;

/// One active project of the portfolio with its report context.
#[derive(Debug, Clone, PartialEq)]
pub struct PortfolioProjectRow {
    pub id: Uuid,
    pub name: String,
    pub generation: i64,
    pub agg_floor_date: Option<NaiveDate>,
    pub raw_floor_date: Option<NaiveDate>,
    pub first_analytic_date: Option<NaiveDate>,
    pub timezone: String,
    pub timezone_next: Option<String>,
    pub timezone_switch_at: Option<DateTime<Utc>>,
    pub timezone_floor_date: Option<NaiveDate>,
    pub timezone_floor_day_start: Option<DateTime<Utc>>,
    /// The requested environment of the project.
    pub environment: Uuid,
    /// The first of its domains by hostname, if it has any.
    pub domain: Option<String>,
    /// `primary_goal_id` and that goal's `definition`.
    pub primary_goal: Option<(Uuid, Value)>,
    /// The latest `ingest_last.last_accepted_at` of the environment.
    pub last_accepted_at: Option<DateTime<Utc>>,
}

/// The organization-wide part of the portfolio's control-plane state.
#[derive(Debug, Clone, PartialEq)]
pub struct PortfolioContext {
    pub projects: Vec<PortfolioProjectRow>,
    /// `max(ingest_outcome_flush.flushed_at)`, as diagnostics reads it.
    pub outcome_flushed_at: Option<DateTime<Utc>>,
}

/// Columns of `public.project` the portfolio reads.
struct ProjectColumns {
    id: Uuid,
    name: Option<String>,
    generation: i64,
    agg_floor_date: Option<NaiveDate>,
    raw_floor_date: Option<NaiveDate>,
    first_analytic_date: Option<NaiveDate>,
    timezone: Option<String>,
    timezone_next: Option<String>,
    timezone_switch_at: Option<DateTime<Utc>>,
    timezone_floor_date: Option<NaiveDate>,
    timezone_floor_day_start: Option<DateTime<Utc>>,
    primary_goal_id: Option<Uuid>,
}

async fn active_projects(tx: &mut Tx<'_>, org: Uuid) -> Result<Vec<ProjectColumns>, ProjectError> {
    let rows = sqlx::query!(
        "/*cp:projects_portfolio_list*/ SELECT id, name, generation, agg_floor_date, raw_floor_date, first_analytic_date, timezone, timezone_next, timezone_switch_at, timezone_floor_date, timezone_floor_day_start, primary_goal_id FROM public.project WHERE organization_id=$1 AND lifecycle_state='active' ORDER BY created_at, id LIMIT 101",
        org
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(ProjectError::db)?;
    Ok(rows
        .into_iter()
        .map(|r| ProjectColumns {
            id: r.id,
            name: r.name,
            generation: r.generation,
            agg_floor_date: r.agg_floor_date,
            raw_floor_date: r.raw_floor_date,
            first_analytic_date: r.first_analytic_date,
            timezone: r.timezone,
            timezone_next: r.timezone_next,
            timezone_switch_at: r.timezone_switch_at,
            timezone_floor_date: r.timezone_floor_date,
            timezone_floor_day_start: r.timezone_floor_day_start,
            primary_goal_id: r.primary_goal_id,
        })
        .collect())
}

async fn environments(
    tx: &mut Tx<'_>,
    projects: &[Uuid],
    kind: &str,
) -> Result<BTreeMap<Uuid, Uuid>, ProjectError> {
    let rows = sqlx::query!(
        "/*cp:projects_portfolio_environments*/ SELECT id, project_id FROM public.environment WHERE project_id=ANY($1) AND kind=$2",
        projects,
        kind
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(ProjectError::db)?;
    Ok(rows.into_iter().map(|r| (r.project_id, r.id)).collect())
}

async fn first_domains(
    tx: &mut Tx<'_>,
    projects: &[Uuid],
) -> Result<BTreeMap<Uuid, String>, ProjectError> {
    let rows = sqlx::query!(
        "/*cp:projects_portfolio_domains*/ SELECT project_id, hostname FROM public.project_domain WHERE project_id=ANY($1) ORDER BY project_id, hostname",
        projects
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(ProjectError::db)?;
    let mut first = BTreeMap::new();
    for row in rows {
        first.entry(row.project_id).or_insert(row.hostname);
    }
    Ok(first)
}

async fn goal_definitions(
    tx: &mut Tx<'_>,
    goals: &[Uuid],
) -> Result<BTreeMap<Uuid, Value>, ProjectError> {
    let rows = sqlx::query!(
        "/*cp:projects_portfolio_goals*/ SELECT id, definition FROM public.goal WHERE id=ANY($1)",
        goals
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(ProjectError::db)?;
    Ok(rows.into_iter().map(|r| (r.id, r.definition)).collect())
}

/// The latest accepted event per environment, of any source class.
async fn last_accepted(
    tx: &mut Tx<'_>,
    environments: &[Uuid],
) -> Result<BTreeMap<Uuid, DateTime<Utc>>, ProjectError> {
    let rows = sqlx::query!(
        "/*cp:projects_portfolio_ingest_last*/ SELECT environment_id, last_accepted_at FROM public.ingest_last WHERE environment_id=ANY($1)",
        environments
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(ProjectError::db)?;
    let mut latest: BTreeMap<Uuid, DateTime<Utc>> = BTreeMap::new();
    for (environment, at) in rows
        .into_iter()
        .filter_map(|r| Some((r.environment_id, r.last_accepted_at?)))
    {
        let entry = latest.entry(environment).or_insert(at);
        *entry = (*entry).max(at);
    }
    Ok(latest)
}

/// One project's row from its columns and the batched lookups. Its name,
/// zone and environment are invariants of an active project
/// (`createProject` sets them): one missing fails the read, never the row.
fn project_row(
    columns: ProjectColumns,
    environments: &BTreeMap<Uuid, Uuid>,
    domains: &mut BTreeMap<Uuid, String>,
    goals: &BTreeMap<Uuid, Value>,
    last: &BTreeMap<Uuid, DateTime<Utc>>,
) -> Result<PortfolioProjectRow, ProjectError> {
    let environment = *environments
        .get(&columns.id)
        .ok_or(ProjectError::Unavailable)?;
    let primary_goal = columns
        .primary_goal_id
        .map(|goal| {
            goals
                .get(&goal)
                .cloned()
                .map(|definition| (goal, definition))
                .ok_or(ProjectError::Unavailable)
        })
        .transpose()?;
    Ok(PortfolioProjectRow {
        domain: domains.remove(&columns.id),
        last_accepted_at: last.get(&environment).copied(),
        id: columns.id,
        name: columns.name.ok_or(ProjectError::Unavailable)?,
        generation: columns.generation,
        agg_floor_date: columns.agg_floor_date,
        raw_floor_date: columns.raw_floor_date,
        first_analytic_date: columns.first_analytic_date,
        timezone: columns.timezone.ok_or(ProjectError::Unavailable)?,
        timezone_next: columns.timezone_next,
        timezone_switch_at: columns.timezone_switch_at,
        timezone_floor_date: columns.timezone_floor_date,
        timezone_floor_day_start: columns.timezone_floor_day_start,
        environment,
        primary_goal,
    })
}

impl PgProjects {
    /// The active projects of `org` (control-plane order; one more than the
    /// organization's limit of 100 at most, so a caller can tell a broken
    /// limit from a full list — review m3) with the report context of each, in the
    /// `kind` environment. The restore pause refuses the whole portfolio,
    /// as it refuses every report that reads ClickHouse.
    pub async fn portfolio_context(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
        kind: &str,
    ) -> Result<PortfolioContext, ProjectError> {
        let mut tx = guard::begin_read(&self.pool).await?;
        let auth = guard::enter_read(&mut tx, digest, rule, org).await?;
        auth.step_up(rule)?;
        if super::diag_shared::reports_paused(&mut tx).await? {
            return Err(ProjectError::ReportsRestoring);
        }
        let columns = active_projects(&mut tx, org).await?;
        let ids: Vec<Uuid> = columns.iter().map(|p| p.id).collect();
        let goal_ids: Vec<Uuid> = columns.iter().filter_map(|p| p.primary_goal_id).collect();
        let environments = environments(&mut tx, &ids, kind).await?;
        let mut domains = first_domains(&mut tx, &ids).await?;
        let goals = goal_definitions(&mut tx, &goal_ids).await?;
        let environment_ids: Vec<Uuid> = environments.values().copied().collect();
        let last = last_accepted(&mut tx, &environment_ids).await?;
        let outcome_flushed_at = diagnostics::max_outcome_flush(&mut tx).await?;
        tx.commit().await.map_err(ProjectError::db)?;
        let projects = columns
            .into_iter()
            .map(|c| project_row(c, &environments, &mut domains, &goals, &last))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(PortfolioContext {
            projects,
            outcome_flushed_at,
        })
    }

    /// Gaps of the portfolio's environments that can merge into a gap
    /// touching `[start, end]`, grouped by environment: the fixed point of
    /// `data_gaps_around`, over every environment at once (a wider hull
    /// only reads more rows; gaps merge per environment).
    pub async fn portfolio_gaps(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        org: Uuid,
        environments: &[Uuid],
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Result<BTreeMap<Uuid, Vec<DataGapRow>>, ProjectError> {
        let mut tx = guard::begin_read(&self.pool).await?;
        let auth = guard::enter_read(&mut tx, digest, rule, org).await?;
        auth.step_up(rule)?;
        let (mut low, mut high) = (start, end);
        let rows = loop {
            let rows = sqlx::query!(
                "/*cp:projects_portfolio_gaps*/ SELECT environment_id, from_ts, to_ts, reason FROM public.data_gaps WHERE environment_id=ANY($1) AND from_ts<=$3 AND to_ts>=$2 ORDER BY environment_id, from_ts, reason",
                environments,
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
        let mut out: BTreeMap<Uuid, Vec<DataGapRow>> = BTreeMap::new();
        for row in rows {
            out.entry(row.environment_id).or_default().push(DataGapRow {
                from_ts: row.from_ts,
                to_ts: row.to_ts,
                reason: row.reason,
            });
        }
        Ok(out)
    }
}

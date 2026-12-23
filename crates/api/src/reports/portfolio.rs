//! `getPortfolioReport` (3-10 S7; metrics.md «Портфель», консилиум Q6).
//!
//! Every active project of the organization in its own timezone with its
//! own «today», `until`, gaps and first analytic day; the totals from sums.
//! One permit and one `report_class` for the whole portfolio — the highest
//! of the projects' routes (a paired «today» cut is `raw`). Without
//! ClickHouse, when any read fails or the raw budget is spent, the whole
//! portfolio is 503: never a partial list. The portfolio has no filters
//! (OpenAPI «Фильтров нет»): `filter` is 422 before any read (S7-9).

use super::portfolio_reads::read_portfolio;
use super::queue::ReportQueueReject;
use super::staging_floor::staging_raw_floor;
use super::{
    DurationGuard, ReportParams, ZoneColumns, reject_to_api, require_environment,
    timezone_history_of,
};
use crate::{
    dto,
    error::ApiError,
    http::{App, Session},
};
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use chrono::NaiveDate;
use chrono_tz::Tz;
use metrilark_ingestion::time::TimezoneHistory;
use metrilark_query::portfolio::{
    PortfolioEnvelope, ProjectFrame, assemble_portfolio, check_portfolio_history, portfolio_class,
    validate_portfolio_query,
};
use metrilark_query::{
    GoalSpec, ReportClass, ReportReject, goal_dim_key, now as report_now, resolve_report_timezone,
    staging_report_raw_floor,
};
use metrilark_storage::projects::{PgProjects, PortfolioProjectRow};
use metrilark_storage::report_ch::RawTable;
use metrilark_storage::report_ch_error::ReportReadError;
use metrilark_storage::report_ch_portfolio::{MAX_PORTFOLIO_PROJECTS, PortfolioScope};
use serde_json::Value;

/// Who asks, about which organization.
pub(super) struct PortfolioCall<'a> {
    pub app: &'a App,
    pub repository: &'a PgProjects,
    pub session: &'a Session,
    pub rule: &'a metrilark_control::authz::Rule,
    pub org: uuid::Uuid,
}

/// One active project with what its plan, its reads and its row need.
pub(super) struct PortfolioProject {
    pub row: PortfolioProjectRow,
    pub zone: Tz,
    /// Canonical name of the zone (`PortfolioProject.timezone`).
    pub timezone: &'static str,
    pub history: TimezoneHistory,
    pub frame: ProjectFrame,
    pub goal: Option<GoalSpec>,
    pub scope: PortfolioScope,
}

pub(super) fn unavailable() -> ApiError {
    reject_to_api(ReportReject::unavailable())
}

/// A ClickHouse read that failed, over-ran its caps included: 503 for the
/// whole portfolio, like no ClickHouse at all. `reason` names the read,
/// `error` its ClickHouse cause.
pub(super) fn read_failed(org: uuid::Uuid, read: &str, error: &ReportReadError) -> ApiError {
    tracing::warn!(
        target: "metrilark_api::reports",
        code = "portfolio_read_failed",
        organization_id = %org,
        reason = read,
        error = error.cause.as_str(),
        "portfolio clickhouse read failed; report unavailable"
    );
    unavailable()
}

/// The portfolio's raw days would count more rows, or take longer, than
/// its raw budget allows (review M1 b): 503 for the whole portfolio.
pub(super) fn over_budget(org: uuid::Uuid, reason: &str, raw_days: usize) -> ApiError {
    tracing::warn!(
        target: "metrilark_api::reports",
        code = "portfolio_raw_over_budget",
        organization_id = %org,
        reason,
        raw_days,
        "portfolio raw budget exceeded; report unavailable"
    );
    unavailable()
}

/// An unknown gap reason or a project row this build cannot read: refused
/// rather than answered without that project.
pub(super) fn internal(org: uuid::Uuid, reason: &str, error: &str) -> ApiError {
    tracing::error!(
        target: "metrilark_api::reports",
        code = "portfolio_fold_failed",
        organization_id = %org,
        reason,
        error,
        "portfolio report fold failed; report refused"
    );
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
}

/// The primary goal as the report reads it: only its condition counts, the
/// name is not shown. The condition is validated on write, so one no report
/// can read is a broken row: the portfolio is refused rather than shown
/// without that project's conversion (review m1, decision S7-12).
fn goal_spec(
    org: uuid::Uuid,
    project: uuid::Uuid,
    goal: uuid::Uuid,
    definition: &Value,
) -> Result<GoalSpec, ApiError> {
    let key = definition
        .get("match")
        .and_then(goal_dim_key)
        .ok_or_else(|| {
            tracing::error!(
                target: "metrilark_api::reports",
                code = "portfolio_fold_failed",
                organization_id = %org,
                project_id = %project,
                goal_id = %goal,
                reason = "primary_goal_unreadable",
                error = "goal.definition.match",
                "portfolio report fold failed; report refused"
            );
            ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
        })?;
    Ok(GoalSpec {
        goal_id: dto::typeid("goal", goal),
        name: String::new(),
        key,
    })
}

/// Generation as ClickHouse keys it; a negative one is a broken row.
fn generation_of(org: uuid::Uuid, row: &PortfolioProjectRow) -> Result<u64, ApiError> {
    u64::try_from(row.generation)
        .map_err(|_| internal(org, "project_generation_invalid", "project.generation"))
}

fn with_raw_floor(project: PortfolioProject, staging: Option<NaiveDate>) -> PortfolioProject {
    let raw_floor = staging_report_raw_floor(project.frame.raw_floor, staging);
    PortfolioProject {
        frame: ProjectFrame {
            raw_floor,
            ..project.frame
        },
        ..project
    }
}

fn project_of(org: uuid::Uuid, row: &PortfolioProjectRow) -> Result<PortfolioProject, ApiError> {
    let unreadable = || internal(org, "project_timezone_unreadable", "project.timezone");
    let history = timezone_history_of(ZoneColumns {
        timezone: &row.timezone,
        next: row.timezone_next.as_deref(),
        switch_at: row.timezone_switch_at,
        floor_date: row.timezone_floor_date,
        floor_day_start: row.timezone_floor_day_start,
    })
    .map_err(|()| unreadable())?;
    let zone: Tz = row.timezone.parse().map_err(|_| unreadable())?;
    let timezone = resolve_report_timezone(None, &row.timezone).map_err(|_| unreadable())?;
    Ok(PortfolioProject {
        zone,
        timezone,
        history,
        frame: ProjectFrame {
            zone,
            first_analytic_date: row.first_analytic_date,
            agg_floor: row.agg_floor_date,
            raw_floor: row.raw_floor_date,
        },
        goal: row
            .primary_goal
            .as_ref()
            .map(|(goal, definition)| goal_spec(org, row.id, *goal, definition))
            .transpose()?,
        scope: PortfolioScope {
            project: row.id,
            environment: row.environment,
            generation: generation_of(org, row)?,
        },
        row: row.clone(),
    })
}

fn required<'a>(value: Option<&'a str>, path: &'static str) -> Result<&'a str, ApiError> {
    value.ok_or_else(|| ApiError::field(path, "required"))
}

/// More active projects than an organization may create (a restore, a
/// transfer, a migration broke the limit): refused, never a partial list
/// (review m3).
fn over_project_limit(org: uuid::Uuid, projects: usize) -> ApiError {
    tracing::error!(
        target: "metrilark_api::reports",
        code = "portfolio_projects_over_limit",
        organization_id = %org,
        projects,
        limit = MAX_PORTFOLIO_PROJECTS,
        "portfolio project list over limit; report unavailable"
    );
    unavailable()
}

pub(super) async fn portfolio_report(
    call: &PortfolioCall<'_>,
    params: &ReportParams,
) -> Result<Response, ApiError> {
    // The portfolio has no FilterQuery (OpenAPI «Фильтров нет»): a filter
    // is a parameter the operation does not take, refused before any read
    // (review M2, decision S7-9).
    if !params.filters.is_empty() {
        return Err(ApiError::field("query.filter", "not_allowed"));
    }
    let environment = require_environment(params.environment.as_deref())?;
    let table = RawTable::of_environment(environment)
        .ok_or_else(|| ApiError::field("query.environment", "invalid_format"))?;
    let from = required(params.from.as_deref(), "query.from")?;
    let to = required(params.to.as_deref(), "query.to")?;
    let org = call.org;
    let ctx = call
        .repository
        .portfolio_context(&call.session.digest, call.rule, org, environment)
        .await
        .map_err(ApiError::from)?;
    if ctx.projects.len() > MAX_PORTFOLIO_PROJECTS {
        return Err(over_project_limit(org, ctx.projects.len()));
    }
    let projects = ctx
        .projects
        .iter()
        .map(|row| project_of(org, row))
        .collect::<Result<Vec<_>, _>>()?;
    let now = report_now();
    let zones: Vec<Tz> = projects.iter().map(|p| p.zone).collect();
    let req = validate_portfolio_query(from, to, params.compare.as_deref(), &zones, now)
        .map_err(reject_to_api)?;
    check_portfolio_history(req.period, projects.iter().map(|p| p.frame.agg_floor))
        .map_err(reject_to_api)?;
    // Staging projects share one staging floor (TTL drops whole days for
    // every staging environment), folded into each raw floor (4-07 S20).
    let projects = match table {
        RawTable::Staging => {
            let staging = staging_raw_floor(call.app, org).await?;
            projects
                .into_iter()
                .map(|project| with_raw_floor(project, staging))
                .collect()
        }
        RawTable::Production => projects,
    };
    let frames: Vec<ProjectFrame> = projects.iter().map(|p| p.frame).collect();
    let class = portfolio_class(&req, &frames);
    let _permit = call
        .app
        .report_queue
        .admit_as(org, call.session.view.user.id, class == ReportClass::Raw)
        .await
        .map_err(ReportQueueReject::into_api_error)?;
    // Duration SLO on every post-admit exit (CH errors included).
    let mut duration = DurationGuard::new(class);
    let Some(client) = call.app.query_ch.as_ref() else {
        return Err(unavailable());
    };
    let reads = read_portfolio(call, client, table, &req, &projects).await?;
    let envelope = PortfolioEnvelope {
        organization_id: dto::typeid("org", org),
        environment: environment.to_owned(),
        processed_until: reads.watermark,
        outcome_flushed_at: ctx.outcome_flushed_at,
    };
    let body = assemble_portfolio(&req, &envelope, &reads.rows);
    duration.record();
    Ok(Json(body).into_response())
}

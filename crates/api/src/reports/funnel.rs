//! `getFunnelReport` (3-05 S4): every non-empty day read raw, counted day
//! by day off the async workers.

use super::queue::ReportQueueReject;
use super::series_gaps::{GapScope, gap_hull, read_gaps};
use super::staging_floor::with_staging_floor;
use super::{
    DurationGuard, ReportParams, base_envelope, refuse_disallowed_filters, reject_to_api,
    report_days, report_environment, require_environment, to_query_facts,
};
use crate::error::ApiError;
use crate::http::{App, Session};
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_control::goal::{FunnelWindow, StepMatch};
use metrilark_metrics::FunnelEvent;
use metrilark_query::population::population_visitors;
use metrilark_query::timeseries::DayBounds;
use metrilark_query::{
    DataGap, DaySource, Freshness, FunnelCounts, GapReason, HiddenPropertyKeys, PeriodPlan,
    ReportClass, ReportFilter, ReportQuery, ReportReject, ReportRequest, assemble_funnel,
    compute_funnel_counts, funnel_route, interval_unavailable, now as report_now,
    parse_funnel_steps, plan_period, select_for_report, validate_report_query,
};
use metrilark_storage::report_ch::ReportEnvironment;
use serde_json::json;
use std::collections::BTreeSet;
use std::sync::Arc;

/// 3-05 S4: getFunnelReport via raw (no `windowFunnel`), report_class=raw.
#[allow(clippy::too_many_arguments)]
pub(super) async fn funnel_report(
    app: &App,
    repository: &metrilark_storage::projects::PgProjects,
    session: &Session,
    rule: &metrilark_control::authz::Rule,
    org: uuid::Uuid,
    project: uuid::Uuid,
    view: &metrilark_storage::projects::ProjectView,
    segments: &[&str],
    params: &ReportParams,
) -> Result<Response, ApiError> {
    let from = params
        .from
        .as_deref()
        .ok_or_else(|| ApiError::field("query.from", "required"))?;
    let to = params
        .to
        .as_deref()
        .ok_or_else(|| ApiError::field("query.to", "required"))?;
    let environment = require_environment(params.environment.as_deref())?;

    let ctx = repository
        .report_context(&session.digest, rule, org, project)
        .await
        .map_err(ApiError::from)?;

    let req = validate_report_query(ReportQuery {
        from,
        to,
        timezone: params.timezone.as_deref(),
        compare: params.compare.as_deref(),
        project_timezone: &view.timezone,
        now: report_now(),
    })
    .map_err(reject_to_api)?;

    // An unknown or foreign funnel is 404 before any retention or budget verdict.
    let funnel_id = segments
        .get(9)
        .and_then(|s| crate::dto::parse_id("fnl", s))
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "not_found"))?;
    let funnel = repository
        .get_funnel(&session.digest, rule, org, project, funnel_id)
        .await
        .map_err(ApiError::from)?;
    let steps: Arc<[StepMatch]> = parse_funnel_steps(&funnel.steps)
        .ok_or_else(|| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error"))?
        .into();
    let window = FunnelWindow::parse(&funnel.window)
        .ok_or_else(|| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error"))?;

    // Funnel always reads raw (ADR-0006 §7): floors here need no ClickHouse;
    // the row budget needs agg_day markers and is checked once they are read,
    // still before any raw row.
    let read_plan = funnel_route();
    // A staging report's raw floor is the later of the project's and the
    // staging floor (4-07 S20), read after the request refusals.
    let ctx = with_staging_floor(app, org, environment, ctx).await?;
    let days = report_days(&ctx, &req)?;
    let raw_floor = days.report_raw_floor(ctx.raw_floor_date);
    read_plan
        .check_floors(req.period, ctx.agg_floor_date, raw_floor)
        .map_err(reject_to_api)?;

    let hidden = repository
        .hidden_property_keys(&session.digest, rule, org, project)
        .await
        .map_err(ApiError::from)?;
    let hidden_set: HiddenPropertyKeys = hidden.into_iter().collect();
    // Probable-identifier / held keys re-checked on every request (privacy.md).
    refuse_disallowed_filters(
        repository,
        (&session.digest).into(),
        rule,
        org,
        project,
        &params.filters,
        &hidden_set,
    )
    .await?;

    let class = read_plan.class(req.period, false);
    let _permit = app
        .report_queue
        .admit_as(org, session.view.user.id, class == ReportClass::Raw)
        .await
        .map_err(ReportQueueReject::into_api_error)?;
    let mut duration = DurationGuard::new(class);

    let Some(client) = app.query_ch.as_ref() else {
        return Err(reject_to_api(ReportReject::unavailable()));
    };

    let env_id = report_environment(
        repository
            .environment_uuid(&session.digest, rule, org, project, environment)
            .await
            .map_err(ApiError::from)?,
        environment,
    )?;

    let generation = u64::try_from(ctx.generation).unwrap_or(1);
    let (storage_facts, processed_until) = metrilark_storage::report_ch::load_day_facts(
        client,
        project,
        env_id.id,
        generation,
        req.period.from,
        req.period.to,
        &app.checkpoint_stream,
    )
    .await
    .map_err(|_| reject_to_api(ReportReject::unavailable()))?;

    let facts = to_query_facts(storage_facts);
    let plan = plan_period(req.period, ctx.raw_floor_date, &facts);
    // The funnel reads raw for every non-empty day, aggregates or not, so the
    // budget sums markers over the whole period (ADR-0006 §7).
    read_plan
        .check_raw_limits(req.period, raw_floor, &facts)
        .map_err(reject_to_api)?;

    // Gaps around its actual interval, before any row (S10c).
    let interval = days
        .bounds()
        .actual_interval(req.period, None, req.now)
        .ok_or_else(|| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error"))?;
    let gap_scope = GapScope {
        report: "getFunnelReport",
        org,
        project,
        environment: env_id.id,
    };
    let merged = read_gaps(
        repository,
        (&session.digest).into(),
        rule,
        gap_scope,
        gap_hull(interval, None),
    )
    .await?;
    let FunnelDays {
        fresh,
        gaps,
        unavailable,
    } = funnel_days(days.bounds(), &req, processed_until, &merged)
        .ok_or_else(|| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error"))?;

    let funnel_json = if unavailable || !req.matches_project_timezone {
        assemble_funnel(
            window,
            &steps,
            None,
            req.matches_project_timezone,
            unavailable,
        )
    } else {
        // A filter keeps the visitor-days it accepts (metrics.md «Фильтры»).
        let hidden_refs: BTreeSet<&str> = hidden_set.iter().collect();
        let scope = FunnelScope {
            client,
            project,
            env_id,
            generation,
            hidden: &hidden_refs,
            filter: &params.filter,
        };
        let counts = funnel_counts_by_day(
            &scope,
            &plan,
            (&req, days.bounds()),
            Arc::clone(&steps),
            window,
        )
        .await?;
        assemble_funnel(window, &steps, Some(&counts), true, false)
    };

    let envelope = base_envelope(
        org,
        project,
        environment,
        &req,
        fresh,
        &plan.legacy_metrics_v_days,
        &gaps,
        funnel_data(funnel_json, &params.filter),
        None,
    );
    duration.record();
    Ok(Json(envelope).into_response())
}

fn funnel_data(funnel: serde_json::Value, filter: &ReportFilter) -> serde_json::Value {
    let mut data = json!({ "funnel": funnel });
    if !filter.is_empty() {
        data["filters"] = filter.to_json();
    }
    data
}

/// Where a funnel reads, and the population it counts.
struct FunnelScope<'a> {
    client: &'a metrilark_storage::clickhouse::AnalyticsHttp,
    project: uuid::Uuid,
    env_id: ReportEnvironment,
    generation: u64,
    hidden: &'a BTreeSet<&'a str>,
    filter: &'a ReportFilter,
}

/// One day's funnel events: the narrow projection, or under a filter the
/// events of the visitor-days it accepts (full rows, for the predicate).
async fn funnel_day_events(
    scope: &FunnelScope<'_>,
    date: NaiveDate,
    cut: Option<DateTime<Utc>>,
) -> Result<Vec<FunnelEvent>, ApiError> {
    if scope.filter.is_empty() {
        return metrilark_storage::report_ch::load_funnel_events(
            scope.client,
            scope.project,
            scope.env_id,
            scope.generation,
            date,
            cut,
        )
        .await
        .map_err(|_| reject_to_api(ReportReject::unavailable()));
    }
    let events = metrilark_storage::report_ch::load_raw_events(
        scope.client,
        scope.project,
        scope.env_id,
        scope.generation,
        date,
        scope.hidden,
        cut,
    )
    .await
    .map_err(|_| reject_to_api(ReportReject::unavailable()))?;
    let filter = scope.filter.clone();
    tokio::task::spawn_blocking(move || {
        let accepted = population_visitors(&events, None, &filter);
        events
            .iter()
            .filter(|e| e.visitor_id.is_some_and(|v| accepted.contains(&v)))
            .map(FunnelEvent::from)
            .collect()
    })
    .await
    .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error"))
}

/// Funnel counts summed day by day (a visitor-day never spans two analytic
/// days, so the sum is exact): one day of raw rows in memory at a time,
/// and the level search runs on the blocking pool, not an async worker.
async fn funnel_counts_by_day(
    scope: &FunnelScope<'_>,
    plan: &PeriodPlan,
    (req, bounds): (&ReportRequest, DayBounds<'_>),
    steps: Arc<[StepMatch]>,
    window: FunnelWindow,
) -> Result<FunnelCounts, ApiError> {
    let mut total = FunnelCounts::zeros(steps.len());
    for day in plan
        .days
        .iter()
        .filter(|day| !matches!(day.source, DaySource::Empty))
    {
        let cut = bounds.day_cut(day.date, None, req.now).cut;
        let events = funnel_day_events(scope, day.date, cut).await?;
        let day_steps = Arc::clone(&steps);
        let day_counts =
            tokio::task::spawn_blocking(move || compute_funnel_counts(&events, &day_steps, window))
                .await
                .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error"))?;
        total = total.plus(&day_counts);
    }
    Ok(total)
}

/// The funnel's days, by the same boundaries as the overview (timezone
/// history and floor in the project timezone, local days in a foreign one).
#[derive(Debug, PartialEq)]
struct FunnelDays {
    fresh: Freshness,
    gaps: Vec<DataGap>,
    /// The actual interval lies wholly in data gaps.
    unavailable: bool,
}

fn funnel_days(
    bounds: DayBounds<'_>,
    req: &ReportRequest,
    processed_until: DateTime<Utc>,
    merged: &[(DateTime<Utc>, DateTime<Utc>, GapReason)],
) -> Option<FunnelDays> {
    let interval = bounds.actual_interval(req.period, None, req.now)?;
    Some(FunnelDays {
        fresh: bounds.freshness(processed_until, req.period, req.now),
        gaps: select_for_report(merged, interval, None),
        unavailable: interval_unavailable(interval, merged),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{NaiveDate, TimeZone};
    use metrilark_ingestion::time::TimezoneHistory;
    use metrilark_query::{Period, ReportDays};

    fn at(day: u32, hour: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, day, hour, 0, 0)
            .single()
            .expect("instant")
    }

    /// UTC → New York at 12.11 00Z: the funnel's 12.11 is the 29-hour day
    /// of the history, as the overview's, not a New York midnight day.
    #[test]
    fn funnel_days_follow_the_timezone_history_across_a_switch() {
        let new_york: chrono_tz::Tz = "America/New_York".parse().expect("zone");
        let utc: chrono_tz::Tz = "UTC".parse().expect("zone");
        let day = NaiveDate::from_ymd_opt(2026, 11, 12).expect("date");
        let req = ReportRequest {
            period: Period { from: day, to: day },
            report_timezone: "America/New_York",
            report_tz: new_york,
            matches_project_timezone: true,
            compare: metrilark_query::CompareMode::None,
            now: at(12, 3),
        };
        let history = TimezoneHistory::from_switches(new_york, [(utc, at(12, 0))]);
        let days = ReportDays::new(&req, history, None);
        // A gap of the switch day's first hours, before New York's midnight.
        let merged = vec![(at(12, 0), at(12, 5), GapReason::JournalNewEpoch)];
        let built = funnel_days(days.bounds(), &req, at(12, 3), &merged).expect("days");
        assert!(
            built.fresh.current_interval_incomplete,
            "12.11 03Z is 12.11 by the history (11.11 in New York)"
        );
        assert_eq!(built.gaps.len(), 1, "the gap lies in the 29-hour 12.11");
        assert!(built.unavailable, "12.11 so far [00Z, 03Z) is in the gap");
    }
}

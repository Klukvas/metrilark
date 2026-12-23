//! `getRealtimeReport` (3-10 S6, metrics.md «Realtime», консилиум Q5).
//!
//! The 30 whole minutes before the watermark from raw: the window's
//! browser pageviews, then the visitor-day events of their visitors for the
//! visit sources; [`realtime_data`] builds the answer off the async workers.
//! `report_class` `aggregates_short` (≤ 1 s, like the dashboard's today from
//! raw), a non-raw permit, 503 without ClickHouse. No filters, properties or
//! single events: the query string carries only `environment`.

use super::queue::ReportQueueReject;
use super::{DurationGuard, ReportParams, reject_to_api, report_environment, require_environment};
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
use chrono::{DateTime, Utc};
use metrilark_query::realtime::{
    RealtimeWindow, realtime_data, realtime_window, window_analytic_dates,
};
use metrilark_query::{GapReason, ReportClass, ReportReject, merge_gaps, now as report_now};
use metrilark_storage::projects::{DataGapRow, PgProjects};
use metrilark_storage::report_ch_realtime::{
    RealtimeLimits, RealtimeReadError, RealtimeScope, RealtimeSpan, load_visitor_days,
    load_watermark, load_window_pageviews,
};
use serde_json::json;

/// Who asks, about which project.
pub(super) struct RealtimeRequest<'a> {
    pub app: &'a App,
    pub repository: &'a PgProjects,
    pub session: &'a Session,
    pub rule: &'a metrilark_control::authz::Rule,
    pub org: uuid::Uuid,
    pub project: uuid::Uuid,
}

fn unavailable() -> ApiError {
    reject_to_api(ReportReject::unavailable())
}

/// A ClickHouse read that failed, over-ran its limits included
/// ([`RealtimeLimits`]): 503 like no ClickHouse at all, never a partial
/// answer. `reason` names the read, `error` its ClickHouse cause.
pub(super) fn read_failed(scope: RealtimeScope, read: &str, error: &RealtimeReadError) -> ApiError {
    tracing::warn!(
        target: "metrilark_api::reports",
        code = "realtime_read_failed",
        project_id = %scope.project,
        environment_id = %scope.environment.id,
        reason = read,
        error = error.cause.as_str(),
        "realtime clickhouse read failed; report unavailable"
    );
    unavailable()
}

/// Visits that do not tile the events F built them from, a lost blocking
/// task or a gap reason this build cannot read: refused rather than
/// answered short. `error` carries the cause where there is one.
fn internal(scope: RealtimeScope, reason: &str, error: &str) -> ApiError {
    tracing::error!(
        target: "metrilark_api::reports",
        code = "realtime_fold_failed",
        project_id = %scope.project,
        environment_id = %scope.environment.id,
        reason,
        error,
        "realtime report fold failed; report refused"
    );
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
}

pub(super) fn join_cause(error: &tokio::task::JoinError) -> &'static str {
    if error.is_panic() {
        "tokio.join_panicked"
    } else {
        "tokio.join_cancelled"
    }
}

/// One gap: `[from, to)` and why.
type Gap = (DateTime<Utc>, DateTime<Utc>, GapReason);

/// The window's pageviews and the visitor-day events behind their sources.
type RealtimeEvents = (
    Vec<metrilark_metrics::RawEvent>,
    Vec<metrilark_metrics::RawEvent>,
);

/// Gap rows as typed gaps; one with a reason this build does not know
/// fails the report (S6 review m3): dropping it would show the minute.
fn parse_gaps(scope: RealtimeScope, rows: Vec<DataGapRow>) -> Result<Vec<Gap>, ApiError> {
    rows.into_iter()
        .map(|row| match GapReason::parse(&row.reason) {
            Some(reason) => Ok((row.from_ts, row.to_ts, reason)),
            None => Err(internal(scope, "unknown_gap_reason", "data_gaps.reason")),
        })
        .collect()
}

/// The window's pageviews and the visitor-day events behind their sources.
async fn load_events(
    client: &metrilark_storage::clickhouse::AnalyticsHttp,
    scope: RealtimeScope,
    window: RealtimeWindow,
    cutoff: DateTime<Utc>,
) -> Result<RealtimeEvents, ApiError> {
    if window.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let (first_day, last_day) = window_analytic_dates(window);
    let span = RealtimeSpan {
        start: window.from,
        end: window.to,
        first_day,
        last_day,
    };
    let limits = RealtimeLimits::DEFAULT;
    let window_events = load_window_pageviews(client, scope, span, limits)
        .await
        .map_err(|e| read_failed(scope, "window", &e))?;
    let visitor_events = load_visitor_days(client, scope, span, cutoff, limits)
        .await
        .map_err(|e| read_failed(scope, "visitors", &e))?;
    Ok((window_events, visitor_events))
}

pub(super) async fn realtime_report(
    request: &RealtimeRequest<'_>,
    params: &ReportParams,
) -> Result<Response, ApiError> {
    let environment = require_environment(params.environment.as_deref())?;
    let (digest, rule, org, project) = (
        &request.session.digest,
        request.rule,
        request.org,
        request.project,
    );
    let ctx = request
        .repository
        .report_context(digest, rule, org, project)
        .await
        .map_err(ApiError::from)?;
    let _permit = request
        .app
        .report_queue
        .admit_as(org, request.session.view.user.id, false)
        .await
        .map_err(ReportQueueReject::into_api_error)?;
    // Duration SLO on every post-admit exit (incl. CH / env errors).
    let mut duration = DurationGuard::new(ReportClass::AggregatesShort);
    let Some(client) = request.app.query_ch.as_ref() else {
        return Err(unavailable());
    };
    let env_uuid = request
        .repository
        .environment_uuid(digest, rule, org, project, environment)
        .await
        .map_err(ApiError::from)?;
    let scope = RealtimeScope {
        project,
        environment: report_environment(env_uuid, environment)?,
        generation: u64::try_from(ctx.generation).unwrap_or(1),
    };
    let now = report_now();
    let watermark = load_watermark(client, &request.app.checkpoint_stream)
        .await
        .map_err(|e| read_failed(scope, "watermark", &e))?;
    let window = realtime_window(watermark, now);
    let gap_rows = request
        .repository
        .data_gaps_around(digest, rule, org, project, env_uuid, window.from, window.to)
        .await
        .map_err(ApiError::from)?;
    let gaps = merge_gaps(parse_gaps(scope, gap_rows)?);
    let cutoff = watermark.unwrap_or(window.to);
    let (window_events, visitor_events) = load_events(client, scope, window, cutoff).await?;
    let data = tokio::task::spawn_blocking(move || {
        realtime_data(window, &window_events, visitor_events, &gaps)
    })
    .await
    .map_err(|e| internal(scope, "blocking_task_lost", join_cause(&e)))?
    .map_err(|_| internal(scope, "visits_do_not_cover_events", "f.visit_mismatch"))?;
    let mut body = json!({
        "version": 1,
        "scope": {
            "organization_id": dto::typeid("org", org),
            "project_id": dto::typeid("prj", project),
            "environment": environment,
        },
        "generated_at": metrilark_query::report_instant(now),
    });
    for key in ["window", "minutes", "pages", "sources", "data_gaps"] {
        body[key] = data[key].clone();
    }
    duration.record();
    Ok(Json(body).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use metrilark_storage::report_ch::{RawTable, ReportEnvironment};

    fn scope() -> RealtimeScope {
        RealtimeScope {
            project: uuid::Uuid::nil(),
            environment: ReportEnvironment {
                id: uuid::Uuid::nil(),
                raw: RawTable::Production,
            },
            generation: 1,
        }
    }

    /// M1: an over-limit read is the CH 503 with Retry-After, not a 500
    /// and not a short answer.
    #[test]
    fn an_overflowing_read_is_temporarily_unavailable() {
        let overflow = RealtimeReadError {
            cause: "clickhouse.too_many_rows_or_bytes".into(),
        };
        let response = read_failed(scope(), "visitors", &overflow).into_response();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(response.headers().contains_key("retry-after"));
    }

    /// m3: a gap reason this build cannot read fails closed.
    #[test]
    fn an_unknown_gap_reason_refuses_the_report() {
        let at = chrono::DateTime::UNIX_EPOCH;
        let rows = vec![DataGapRow {
            from_ts: at,
            to_ts: at,
            reason: "from_a_newer_build".into(),
        }];
        let error = parse_gaps(scope(), rows).expect_err("fails closed");
        assert_eq!(
            error.into_response().status(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }
}

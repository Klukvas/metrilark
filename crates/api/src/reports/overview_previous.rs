//! The previous side of a filtered overview or goals report before any of
//! its reads: its day facts and plan, whether its interval lies in a gap,
//! and the refusal of its retention floors (`history_not_retained`, then
//! `raw_not_retained`).

use super::side_totals::side_dates;
use super::{reject_to_api, to_query_facts};
use crate::error::ApiError;
use crate::http::App;
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_query::{
    CompareMode, DayFacts, DaySourceRule, GapReason, Interval, PeriodPlan, PreviousPeriod,
    ReportDays, ReportReject, ReportRequest, comparison_error, comparison_raw_before_floor,
    interval_unavailable, plan_period,
};
use metrilark_storage::clickhouse::AnalyticsHttp;
use metrilark_storage::projects::ProjectReportContext;
use metrilark_storage::report_ch::ReportEnvironment;
use serde_json::Value;
use std::collections::BTreeMap;

pub(super) struct PreviousSetup {
    pub req: ReportRequest,
    pub plan: PeriodPlan,
    pub facts: BTreeMap<NaiveDate, DayFacts>,
    pub until: Option<DateTime<Utc>>,
    pub unavailable: bool,
    /// The `errors[comparison]` entry of a floor the side starts before.
    pub refusal: Option<Value>,
}

/// Where and what the previous side reads.
pub(super) struct PreviousScope<'a> {
    pub app: &'a App,
    pub client: &'a AnalyticsHttp,
    pub project: uuid::Uuid,
    pub env_id: ReportEnvironment,
    pub generation: u64,
    pub ctx: &'a ProjectReportContext,
    pub interval: Option<Interval>,
    pub gaps: &'a [(DateTime<Utc>, DateTime<Utc>, GapReason)],
}

/// The previous side of `req`'s comparison `previous`, on the report's
/// days (`ReportDays`, S10b); `rules` are the day sources of its reads
/// (KPI, then goal cells). `history_not_retained` is known from the
/// control plane, so a side refused by it reads nothing, its day markers
/// included.
pub(super) async fn previous_setup(
    scope: PreviousScope<'_>,
    days: &ReportDays,
    req: &ReportRequest,
    previous: &PreviousPeriod,
    rules: [Option<DaySourceRule>; 2],
) -> Result<PreviousSetup, ApiError> {
    let bounds = days.bounds();
    let raw_floor = scope.ctx.raw_floor_date;
    let previous_req = ReportRequest {
        period: previous.period,
        report_timezone: req.report_timezone,
        report_tz: req.report_tz,
        matches_project_timezone: req.matches_project_timezone,
        compare: CompareMode::None,
        now: req.now,
    };
    let unavailable = scope
        .interval
        .is_some_and(|interval| interval_unavailable(interval, scope.gaps));
    // Floor checks: history first, then raw (stage-3.md priority).
    let history =
        bounds.previous_history_refusal(previous, req.period, req.now, scope.ctx.agg_floor_date);
    if let Some(refusal) = history {
        return Ok(PreviousSetup {
            req: previous_req,
            plan: plan_period(previous.period, raw_floor, &BTreeMap::new()),
            facts: BTreeMap::new(),
            until: previous.until,
            unavailable,
            refusal: Some(refusal),
        });
    }
    let dates = side_dates(days, previous.period);
    let (storage_facts, _) = metrilark_storage::report_ch::load_day_facts(
        scope.client,
        scope.project,
        scope.env_id.id,
        scope.generation,
        dates.from,
        dates.to,
        &scope.app.checkpoint_stream,
    )
    .await
    .map_err(|_| reject_to_api(ReportReject::unavailable()))?;
    let facts = to_query_facts(storage_facts);
    let plan = plan_period(previous.period, raw_floor, &facts);
    let until_day = bounds.until_day(previous.until);
    let raw_gone = rules.into_iter().flatten().any(|rule| {
        comparison_raw_before_floor(
            &plan,
            until_day,
            raw_floor,
            rule.partial_aggregates_need_raw,
            rule.force_raw,
        )
    });
    let refusal = raw_gone.then(|| {
        comparison_error(
            "raw_not_retained",
            "Подробные данные прошлого периода уже удалены сроком хранения.",
        )
    });
    Ok(PreviousSetup {
        req: previous_req,
        plan,
        facts,
        until: previous.until,
        unavailable,
        refusal,
    })
}

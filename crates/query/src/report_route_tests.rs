//! Routes of every report form (ADR-0006 §7, консилиум 3-10 Q1/Q3/Q4).

use crate::report_route::{RouteForm, RouteReport, report_route};
use crate::request::{ReportQuery, ReportRequest, validate_report_query};
use crate::slo::ReportClass;
use crate::timeseries::SeriesInterval;
use chrono::{TimeZone, Utc};

fn request(from: &str, to: &str, timezone: Option<&str>, compare: Option<&str>) -> ReportRequest {
    validate_report_query(ReportQuery {
        from,
        to,
        timezone,
        compare,
        project_timezone: "Etc/UTC",
        now: Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap(),
    })
    .expect("valid request")
}

fn past() -> ReportRequest {
    request("2026-11-01", "2026-11-10", None, None)
}

fn route_of(
    report: RouteReport,
    req: &ReportRequest,
    filters: &[&str],
    goal: bool,
    series: Option<(&'static str, SeriesInterval)>,
) -> (bool, bool, bool, bool) {
    let filters: Vec<String> = filters.iter().map(|f| (*f).to_owned()).collect();
    let route = report_route(&RouteForm {
        report,
        req,
        filters: &filters,
        goal,
        series,
    });
    (
        route.raw_path,
        route.class(req.period, false) == ReportClass::Raw,
        route.budget_period,
        route.budget_both_sides,
    )
}

#[test]
fn plain_reports_stay_on_aggregates() {
    let req = past();
    for report in [
        RouteReport::Overview,
        RouteReport::Breakdown,
        RouteReport::Goals,
    ] {
        assert_eq!(
            route_of(report, &req, &[], false, None),
            (false, false, false, false),
            "{report:?}"
        );
    }
    let day = Some(("pageviews", SeriesInterval::Day));
    assert_eq!(
        route_of(RouteReport::Timeseries, &req, &[], false, day),
        (false, false, false, false)
    );
    let hourly_counter = Some(("pageviews", SeriesInterval::Hour));
    assert_eq!(
        route_of(RouteReport::Timeseries, &req, &[], false, hourly_counter),
        (false, false, false, false),
        "hourly counters come from agg_15m (Q1)"
    );
}

#[test]
fn funnel_reads_raw_over_its_period() {
    assert_eq!(
        route_of(RouteReport::Funnel, &past(), &[], false, None),
        (true, true, true, false)
    );
}

#[test]
fn goal_forms_read_raw() {
    let req = past();
    let foreign = request("2026-11-01", "2026-11-10", Some("Europe/Kyiv"), None);
    assert_eq!(
        route_of(RouteReport::Overview, &req, &[], true, None),
        (false, false, false, false),
        "overview goal in the project timezone: aggregates"
    );
    assert_eq!(
        route_of(RouteReport::Overview, &foreign, &[], true, None),
        (true, true, true, false),
        "goal cells by report dates"
    );
    assert_eq!(
        route_of(RouteReport::Goals, &foreign, &[], false, None),
        (true, true, true, false)
    );
    assert_eq!(
        route_of(RouteReport::Breakdown, &req, &[], true, None),
        (true, true, false, true),
        "breakdown with goal: raw over both sides (Q3)"
    );
    assert_eq!(
        route_of(RouteReport::Breakdown, &foreign, &[], true, None),
        (true, true, true, true)
    );
}

#[test]
fn hourly_unique_and_filtered_hours_read_raw() {
    let req = past();
    let hourly_visitors = Some(("visitors", SeriesInterval::Hour));
    assert_eq!(
        route_of(RouteReport::Timeseries, &req, &[], false, hourly_visitors),
        (true, true, false, true)
    );
    let hourly_counter = Some(("pageviews", SeriesInterval::Hour));
    assert_eq!(
        route_of(
            RouteReport::Timeseries,
            &req,
            &["path:is:/x"],
            false,
            hourly_counter
        ),
        (true, true, false, true)
    );
    let hourly_goal = Some(("goal_events", SeriesInterval::Hour));
    assert_eq!(
        route_of(RouteReport::Timeseries, &req, &[], true, hourly_goal),
        (true, true, false, true)
    );
}

#[test]
fn paired_until_of_a_breakdown_is_class_raw_only() {
    // Today is in the period: the paired `until` cuts a past aggregate day.
    let req = request("2026-11-05", "2026-11-11", None, Some("previous_period"));
    assert_eq!(
        route_of(RouteReport::Breakdown, &req, &[], false, None),
        (false, true, false, false)
    );
    assert_eq!(
        route_of(RouteReport::Overview, &req, &[], false, None),
        (false, false, false, false)
    );
}

#[test]
fn form_raw_of_an_overview_or_breakdown_is_the_raw_route() {
    let req = past();
    let foreign = request("2026-11-01", "2026-11-10", Some("Europe/Kyiv"), None);
    let multi = ["browser:is:Chrome", "os:is:macOS"];
    assert_eq!(
        route_of(RouteReport::Overview, &req, &multi, false, None),
        (true, true, true, false)
    );
    assert_eq!(
        route_of(
            RouteReport::Breakdown,
            &req,
            &["prop:plan:is:pro"],
            false,
            None
        ),
        (true, true, true, false)
    );
    assert_eq!(
        route_of(RouteReport::Breakdown, &foreign, &[], false, None),
        (true, true, true, false),
        "ADR-0006 §7: breakdown in a foreign timezone"
    );
    assert_eq!(
        route_of(RouteReport::Overview, &foreign, &[], false, None),
        (false, false, false, false),
        "a foreign overview folds agg_15m"
    );
    assert_eq!(
        route_of(
            RouteReport::Overview,
            &req,
            &["browser:is:Chrome"],
            false,
            None
        ),
        (false, false, false, false),
        "one exact value stays on aggregates until a day's tail says otherwise"
    );
    assert_eq!(
        route_of(
            RouteReport::Overview,
            &req,
            &["browser:contains:Chr"],
            false,
            None
        ),
        (true, true, true, false),
        "3-10 S9-1: contains is not exact on aggregates"
    );
    assert_eq!(
        route_of(
            RouteReport::Breakdown,
            &req,
            &["browser:is:Chrome"],
            false,
            None
        ),
        (true, true, true, false),
        "a filtered breakdown reads raw"
    );
}

mod limits {
    use super::past;
    use crate::error::ReportReject;
    use crate::estimate::{EstimateInputs, estimate_limits, range_estimate};
    use crate::report_route::{RouteReport, funnel_route, goals_route};
    use crate::routing::{AggDayMarker, CURRENT_METRICS_V, DayFacts, SourceCursor};
    use chrono::NaiveDate;
    use serde_json::json;
    use std::collections::BTreeMap;

    fn d(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, day).unwrap()
    }

    fn facts(events: u64) -> BTreeMap<NaiveDate, DayFacts> {
        (1..=10)
            .map(|day| {
                let marker = AggDayMarker {
                    metrics_v: CURRENT_METRICS_V,
                    source: SourceCursor {
                        epoch: 1,
                        txid: 1,
                        seq: 1,
                    },
                    events,
                };
                (
                    d(day),
                    DayFacts {
                        marker: Some(marker),
                        max_dirty: None,
                    },
                )
            })
            .collect()
    }

    fn inputs(
        facts: &BTreeMap<NaiveDate, DayFacts>,
        agg: Option<u32>,
        raw: Option<u32>,
    ) -> EstimateInputs<'_> {
        EstimateInputs {
            period: past().period,
            agg_floor: agg.map(d),
            raw_floor: raw.map(d),
            facts,
        }
    }

    fn never() -> Result<Result<(), ReportReject>, ()> {
        panic!("the two-sided planner must not run")
    }

    #[test]
    fn history_comes_first_on_either_route() {
        let facts = facts(5_000_000);
        let route = funnel_route();
        let verdict = estimate_limits(&route, inputs(&facts, Some(3), Some(5)), never).unwrap();
        assert_eq!(
            range_estimate(RouteReport::Funnel, &route, verdict).unwrap(),
            json!({
                "report": "funnel", "route": "raw", "allowed": false,
                "limit_reason": "history_not_retained",
                "allowed_period": {"from": "2026-11-03", "to": "2026-11-10", "max_days": 8}
            })
        );
        let aggregates = goals_route(&past(), &[]).read_plan;
        let verdict =
            estimate_limits(&aggregates, inputs(&facts, Some(3), Some(5)), never).unwrap();
        assert_eq!(verdict.unwrap_err().code(), "history_not_retained");
    }

    #[test]
    fn aggregates_route_has_no_raw_limits() {
        let facts = facts(50_000_000);
        let route = goals_route(&past(), &[]).read_plan;
        let verdict = estimate_limits(&route, inputs(&facts, None, Some(5)), never).unwrap();
        assert_eq!(
            range_estimate(RouteReport::Goals, &route, verdict).unwrap(),
            json!({"report": "goals", "route": "aggregates", "allowed": true})
        );
    }

    #[test]
    fn raw_not_retained_is_clipped_to_the_floor_and_then_the_budget() {
        // 5 M a day: from the floor (6 days, 30 M) only 4 days fit 20 M.
        let facts = facts(5_000_000);
        let route = funnel_route();
        let verdict = estimate_limits(&route, inputs(&facts, None, Some(5)), never).unwrap();
        let estimate = range_estimate(RouteReport::Funnel, &route, verdict).unwrap();
        assert_eq!(estimate["limit_reason"], "raw_not_retained");
        assert_eq!(
            estimate["allowed_period"],
            json!({"from": "2026-11-07", "to": "2026-11-10", "max_days": 4})
        );
    }

    /// S5-2: the report refuses with the estimate's `allowed_period`, and
    /// before ClickHouse only a period wholly before the floor.
    #[test]
    fn report_raw_not_retained_matches_the_estimate() {
        let facts = facts(5_000_000);
        let route = funnel_route();
        let period = past().period;
        route
            .check_floors(period, None, Some(d(5)))
            .expect("the floor lies inside the period: decided with the markers");
        let report = route
            .check_raw_limits(period, Some(d(5)), &facts)
            .unwrap_err();
        let estimate = estimate_limits(&route, inputs(&facts, None, Some(5)), never)
            .unwrap()
            .unwrap_err();
        assert_eq!(report, estimate);
        assert_eq!(
            report.details().expect("details")["allowed_period"],
            json!({"from": "2026-11-07", "to": "2026-11-10", "max_days": 4})
        );
        let before = route.check_floors(period, None, Some(d(11))).unwrap_err();
        assert_eq!(before.code(), "raw_not_retained");
        assert!(
            before
                .details()
                .is_none_or(|d| d.get("allowed_period").is_none())
        );
    }

    #[test]
    fn two_sided_planner_runs_last() {
        let facts = facts(1);
        let mut route = funnel_route();
        route.budget_period = false;
        route.budget_both_sides = true;
        let rejected = estimate_limits(&route, inputs(&facts, None, None), || {
            Ok::<_, ()>(Err(ReportReject::range_too_large(d(9), d(10))))
        })
        .unwrap();
        assert_eq!(rejected.unwrap_err().code(), "range_too_large");
        let failed = estimate_limits(&route, inputs(&facts, None, None), || Err("boundary"));
        assert_eq!(failed, Err("boundary"));
        // An earlier limit wins and the planner does not run.
        estimate_limits(&route, inputs(&facts, Some(3), None), never)
            .unwrap()
            .unwrap_err();
    }

    #[test]
    fn a_reject_that_is_not_a_limit_is_not_an_estimate() {
        let route = funnel_route();
        let verdict = Err(ReportReject::unavailable());
        assert_eq!(
            range_estimate(RouteReport::Funnel, &route, verdict),
            Err(ReportReject::unavailable())
        );
    }
}

//! Golden 39 (3-10 S9): every filtered overview with `goal_id` through the
//! filter parse, the report population of the day, the KPI assembly and the
//! goal row — `data` whole, `filters` included. The HTTP chain of every
//! filtered report is e2e-golden's.

use crate::compare::CompareMode;
use crate::filter::ReportFilter;
use crate::goal_rows::{GoalsPeriodSide, goals_baseline, overview_metrics_with_goal};
use crate::goals::VisitorsSide;
use crate::golden_goals::{as_numbers, goal_specs, raw_event, reports, validated};
use crate::golden_inputs::input_events;
use crate::overview::{SideTotals, assemble_metrics};
use crate::population::{DayCut, population_day_side};
use crate::routing::matching_day_cut;
use chrono_tz::Tz;
use metrilark_metrics::RawEvent;
use serde_json::{Value, json};

fn expressions(report: &Value) -> Vec<String> {
    report["request"]["query"]["filter"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|value| value.as_str().expect("expression").to_owned())
        .collect()
}

#[test]
fn golden_39_filtered_overviews_with_goal() {
    let golden: Value = serde_json::from_str(include_str!(
        "../../../docs/contracts/fixtures/golden/39-filter-levels.json"
    ))
    .expect("golden 39");
    let tz_name = golden["project"]["timezone"].as_str().expect("timezone");
    let tz: Tz = tz_name.parse().expect("project tz");
    let specs = goal_specs(&golden);
    let mut compared = 0;
    for report in reports(&golden, "getOverviewReport") {
        let filter = ReportFilter::parse(&expressions(report)).expect("filter");
        if filter.is_empty() {
            continue;
        }
        let query = &report["request"]["query"];
        let environment = query["environment"].as_str().expect("environment");
        let spec = specs
            .iter()
            .find(|spec| query["goal_id"] == spec.goal_id.as_str())
            .expect("goal");
        let req = validated(&golden, report);
        assert_eq!(req.period.from, req.period.to, "one day");
        let day = req.period.from;
        let events: Vec<RawEvent> = input_events(&golden, tz)
            .iter()
            .filter(|input| input.environment == environment && input.analytic_date == day)
            .map(|input| raw_event(input, tz_name))
            .collect();
        let cut = matching_day_cut(day, None, req.report_tz, req.now).cut;
        let (totals, cells) = population_day_side(
            &events,
            DayCut::project_day(cut),
            &filter,
            std::slice::from_ref(&spec.key),
            day,
        );
        let metrics = assemble_metrics(
            SideTotals {
                totals,
                unavailable: false,
            },
            None,
            CompareMode::None,
            false,
            true,
        );
        let days = [day];
        let metrics = overview_metrics_with_goal(
            metrics,
            spec,
            GoalsPeriodSide {
                cells: &cells,
                days: &days,
                unavailable: false,
                visitors: VisitorsSide {
                    visitors: totals.visitors,
                    unavailable: false,
                },
            },
            &goals_baseline(CompareMode::None, None, false, None),
            true,
        );
        let data = json!({ "metrics": metrics, "filters": filter.to_json() });
        assert_eq!(
            as_numbers(&data),
            as_numbers(&report["response"]["data"]),
            "39: {query}"
        );
        compared += 1;
    }
    assert_eq!(compared, 16);
}

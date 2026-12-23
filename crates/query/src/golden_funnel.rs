//! Golden funnel fixtures 11/18/25 driven from the fixture JSON (3-05 S4).
//!
//! Events come from `inputs`, funnel definitions (steps, window) from
//! `project.funnels`, the report timezone / period / `now` from each
//! `getFunnelReport` request; the whole `data.funnel` object is compared.
//!
//! Not produced at this layer (see also `golden_inputs`): device class is
//! desktop and nothing is a bot or diagnostic (all fixture user agents are
//! Safari on macOS), `batch_index` is 0 (one event per input), and the funnel
//! is never fully in a data gap (no gaps in inputs; every expected
//! `data_gaps` is empty — asserted below).

use crate::funnel::{assemble_funnel, compute_funnel_counts, parse_funnel_steps};
use crate::golden_inputs::{input_events, timestamp};
use crate::request::{ReportQuery, validate_report_query};
use crate::routing::matching_day_cut;
use chrono_tz::Tz;
use metrilark_control::goal::FunnelWindow;
use metrilark_metrics::{BillClass, DeviceType, FunnelEvent};
use serde_json::Value;

fn events_from_inputs(golden: &Value, project_tz: Tz) -> Vec<FunnelEvent> {
    input_events(golden, project_tz)
        .into_iter()
        .map(|input| FunnelEvent {
            source_class: input.source_class,
            event_id: input.event_id,
            accepted_at: input.accepted_at,
            analytic_date: input.analytic_date,
            batch_index: 0,
            visitor_id: input.visitor_id,
            name: input.name,
            t_raw: input.t_raw,
            path: input.path,
            device_type: DeviceType::Desktop,
            bill_class: BillClass::Billable,
        })
        .collect()
}

fn funnel_definition<'a>(golden: &'a Value, funnel_id: &str) -> &'a Value {
    golden["project"]["funnels"]
        .as_array()
        .expect("project.funnels")
        .iter()
        .find(|f| f["id"] == funnel_id)
        .unwrap_or_else(|| panic!("funnel {funnel_id} missing in project.funnels"))
}

/// Run every `getFunnelReport` of a fixture through our code; returns how many.
fn assert_funnel_reports(fixture: &str) -> usize {
    let golden: Value = serde_json::from_str(fixture).expect("golden JSON");
    let project_tz_name = golden["project"]["timezone"].as_str().expect("timezone");
    let project_tz: Tz = project_tz_name.parse().expect("project tz");
    let events = events_from_inputs(&golden, project_tz);

    let reports: Vec<&Value> = golden["expected"]["reports"]
        .as_array()
        .expect("reports")
        .iter()
        .filter(|r| r["request"]["operation"] == "getFunnelReport")
        .collect();
    for report in &reports {
        let request = &report["request"];
        let funnel_id = request["path"]["funnel_id"].as_str().expect("funnel_id");
        let definition = funnel_definition(&golden, funnel_id);
        let steps = parse_funnel_steps(&definition["steps"]).expect("fixture steps");
        let window = FunnelWindow::parse(definition["window"].as_str().expect("window"))
            .expect("fixture window");

        let query = &request["query"];
        let req = validate_report_query(ReportQuery {
            from: query["from"].as_str().expect("from"),
            to: query["to"].as_str().expect("to"),
            timezone: query["timezone"].as_str(),
            compare: query["compare"].as_str(),
            project_timezone: project_tz_name,
            now: timestamp(&report["response"], "generated_at"),
        })
        .expect("fixture query is valid");
        assert_eq!(
            report["response"]["data_gaps"],
            Value::Array(vec![]),
            "harness assumes no gaps: {funnel_id}"
        );

        let got = if req.matches_project_timezone {
            let in_period: Vec<FunnelEvent> = events
                .iter()
                .filter(|e| (req.period.from..=req.period.to).contains(&e.analytic_date))
                .filter(|e| {
                    matching_day_cut(e.analytic_date, None, req.report_tz, req.now)
                        .cut
                        .is_none_or(|cut| e.accepted_at < cut)
                })
                .cloned()
                .collect();
            let counts = compute_funnel_counts(&in_period, &steps, window);
            assemble_funnel(window, &steps, Some(&counts), true, false)
        } else {
            assemble_funnel(window, &steps, None, false, false)
        };
        let want = &report["response"]["data"]["funnel"];
        assert_eq!(&got, want, "{funnel_id} tz={:?}", query["timezone"]);
    }
    reports.len()
}

#[test]
fn golden_11_funnel_order_from_fixture() {
    let reports = assert_funnel_reports(include_str!(
        "../../../docs/contracts/fixtures/golden/11-funnel-order.json"
    ));
    assert_eq!(reports, 1);
}

#[test]
fn golden_18_funnel_window_from_fixture() {
    // Four windows in the project timezone plus one foreign-timezone null.
    let reports = assert_funnel_reports(include_str!(
        "../../../docs/contracts/fixtures/golden/18-funnel-window.json"
    ));
    assert_eq!(reports, 5);
}

#[test]
fn golden_25_repeated_funnel_steps_from_fixture() {
    // Repeated step and the no_denominator funnel.
    let reports = assert_funnel_reports(include_str!(
        "../../../docs/contracts/fixtures/golden/25-repeated-funnel-steps.json"
    ));
    assert_eq!(reports, 2);
}

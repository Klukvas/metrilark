//! Golden 38 and 50 (`getRealtimeReport`) through [`realtime_data`], the
//! function the handler runs, from fixture inputs. The ClickHouse reads are
//! modelled by their predicates: the window's metric browser pageviews
//! (`realtime_window.ch.sql`) and the visitor-day events of their visitors
//! accepted before the watermark (`realtime_visitors.ch.sql`). The watermark
//! is the fixture clock's: the report moment − 31 s (golden.py
//! `WATERMARK_LAG`), none when `worker_has_watermark` is false. `window`,
//! `minutes`, `pages`, `sources` and `data_gaps` are compared whole;
//! `version`, `scope` and `generated_at` are the handler's envelope.

use crate::gaps::{GapReason, merge_gaps};
use crate::golden_goals::raw_event;
use crate::golden_inputs::{input_events, timestamp};
use crate::golden_timeseries::normalized;
use crate::realtime::{realtime_data, realtime_window, window_analytic_dates};
use chrono::{DateTime, Duration, Utc};
use chrono_tz::Tz;
use metrilark_metrics::{RawEvent, is_metric_event, is_pageview_event};
use serde_json::Value;
use std::collections::BTreeSet;

/// golden.py `WATERMARK_LAG`.
const WATERMARK_LAG_SECONDS: i64 = 31;

type Gap = (DateTime<Utc>, DateTime<Utc>, GapReason);

fn environment_events(golden: &Value, environment: &str) -> Vec<RawEvent> {
    let zone: Tz = golden["project"]["timezone"]
        .as_str()
        .expect("timezone")
        .parse()
        .expect("zone");
    input_events(golden, zone)
        .iter()
        .filter(|input| input.environment == environment)
        .map(|input| raw_event(input, zone.name()))
        .collect()
}

fn environment_gaps(golden: &Value, environment: &str) -> Vec<Gap> {
    merge_gaps(
        golden["project"]["data_gaps"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|gap| gap["environment"] == environment)
            .map(|gap| {
                let reason = gap["reason"].as_str().expect("reason");
                (
                    timestamp(gap, "from"),
                    timestamp(gap, "to"),
                    GapReason::parse(reason).expect("known reason"),
                )
            })
            .collect(),
    )
}

fn realtime_response(golden: &Value, request: &Value) -> Value {
    let environment = request["query"]["environment"]
        .as_str()
        .expect("environment");
    let now = timestamp(request, "now");
    let watermark = (request["worker_has_watermark"] != false)
        .then(|| now - Duration::seconds(WATERMARK_LAG_SECONDS));
    let window = realtime_window(watermark, now);
    let events = environment_events(golden, environment);
    // realtime_window.ch.sql: metric browser pageviews of the window, its
    // analytic dates pruned by window_analytic_dates.
    let (first_day, last_day) = window_analytic_dates(window);
    let window_events: Vec<RawEvent> = events
        .iter()
        .filter(|e| is_metric_event(e) && is_pageview_event(e))
        .filter(|e| window.from <= e.accepted_at && e.accepted_at < window.to)
        .filter(|e| first_day <= e.analytic_date && e.analytic_date <= last_day)
        .cloned()
        .collect();
    // realtime_visitors.ch.sql: the days and the visitors of those events
    // (each an IN subquery), accepted before the watermark.
    let with_visitor = || window_events.iter().filter(|e| e.visitor_id.is_some());
    let days: BTreeSet<_> = with_visitor().map(|e| e.analytic_date).collect();
    let visitors: BTreeSet<_> = with_visitor().filter_map(|e| e.visitor_id).collect();
    let cutoff = watermark.unwrap_or(window.to);
    let visitor_events: Vec<RawEvent> = events
        .into_iter()
        .filter(|e| e.accepted_at < cutoff && days.contains(&e.analytic_date))
        .filter(|e| e.visitor_id.is_some_and(|v| visitors.contains(&v)))
        .collect();
    realtime_data(
        window,
        &window_events,
        visitor_events,
        &environment_gaps(golden, environment),
    )
    .expect("visits tile the events")
}

fn assert_realtime(case: &str, golden: &Value) -> usize {
    let reports = golden["expected"]["reports"].as_array().expect("reports");
    for (index, report) in reports.iter().enumerate() {
        let data = realtime_response(golden, &report["request"]);
        let response = &report["response"];
        for key in ["window", "minutes", "pages", "sources", "data_gaps"] {
            assert_eq!(
                normalized(&data[key]),
                normalized(&response[key]),
                "golden {case} report {index}: {key}"
            );
        }
    }
    reports.len()
}

fn golden(text: &str) -> Value {
    serde_json::from_str(text).expect("golden fixture")
}

#[test]
fn golden_38_realtime_window_from_fixture() {
    // Whole minutes before the watermark; the source of a visit begun
    // before the window; bots, server and custom events out; top-10 order
    // with null last; staging empty; no watermark → an empty window.
    let case = golden(include_str!(
        "../../../docs/contracts/fixtures/golden/38-realtime-window.json"
    ));
    assert_eq!(assert_realtime("38", &case), 3);
}

#[test]
fn golden_50_realtime_data_gaps_from_fixture() {
    // Minutes wholly in merged gaps are null data_unavailable; a gap
    // covering part of a minute leaves it counted; staging all in a gap.
    let case = golden(include_str!(
        "../../../docs/contracts/fixtures/golden/50-realtime-data-gaps.json"
    ));
    assert_eq!(assert_realtime("50", &case), 2);
}

//! Unit tests of breakdown rows with `goal_id` (3-10 S4).

use super::*;
use crate::golden_harness::raw;
use chrono::{Duration, TimeZone};
use metrilark_metrics::{BillClass, DeviceType};
use metrilark_metrics::{SourceClass, SourceCursor};
use std::collections::BTreeMap;

fn t(minutes: i64) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap() + Duration::minutes(minutes)
}

/// A server event: no visitor, no URL.
fn raw_server(name: &str, accepted: DateTime<Utc>, event_id: &str) -> RawEvent {
    let mut event = raw(None, name, accepted, accepted, "", event_id);
    event.source_class = SourceClass::TrustedServer;
    event
}

fn page_goal(path: &str) -> GoalDimKey {
    GoalDimKey {
        dimension: "path",
        value: path.into(),
        source_class: "public_browser",
        pageview: true,
        trusted_server: false,
    }
}

fn server_goal(name: &str) -> GoalDimKey {
    GoalDimKey {
        dimension: "name",
        value: name.into(),
        source_class: "trusted_server",
        pageview: false,
        trusted_server: true,
    }
}

/// v1: /start → /Done (one visit), v2: /done, a server `signup`.
fn day_events() -> Vec<RawEvent> {
    vec![
        raw(Some(1), "pageview", t(0), t(0), "/start", "e1"),
        raw(Some(1), "pageview", t(1), t(1), "/Done", "e2"),
        raw(Some(2), "pageview", t(2), t(2), "/done", "e3"),
        raw_server("signup", t(3), "e4"),
    ]
}

fn side(goal_events: u64, converted: u64) -> GoalSide {
    GoalSide {
        goal_events,
        converted_visitor_days: converted,
        unavailable: false,
    }
}

#[test]
fn event_dimension_counts_goal_by_event_value_and_converts_the_whole_day() {
    let day = fold_breakdown_goal_day(
        day_events(),
        "path",
        AcceptedWindow::default(),
        &page_goal("/Done"),
    )
    .unwrap();
    // /Done itself: 1 goal event; v1 converted on /start as well (the goal
    // anywhere in the visitor-day); v2 did not.
    assert_eq!(day.goals["/Done"], side(1, 1));
    assert_eq!(day.goals["/start"], side(0, 1));
    assert_eq!(day.goals["/done"], side(0, 0));
    // The server event ranks its (empty) path but is not `events`.
    let null = day.rows.by_value[""];
    assert_eq!((null.events, null.rank_only_events), (0, 1));
}

#[test]
fn server_goal_events_of_an_event_dimension_go_by_their_own_value() {
    let day = fold_breakdown_goal_day(
        day_events(),
        "path",
        AcceptedWindow::default(),
        &server_goal("signup"),
    )
    .unwrap();
    assert_eq!(day.goals[""], side(1, 0));
    assert_eq!(day.goals["/Done"], side(0, 0));
}

#[test]
fn server_goal_events_of_a_visit_dimension_take_their_own_value() {
    let day = fold_breakdown_goal_day(
        day_events(),
        "entry_path",
        AcceptedWindow::default(),
        &server_goal("signup"),
    )
    .unwrap();
    // No entry path of its own: the null row, which F has no cell for — it
    // is ranked by the event and shows zero counters.
    assert_eq!(day.goals[""], side(1, 0));
    let null = day.rows.by_value[""];
    assert_eq!(
        null,
        DimTotals {
            rank_only_events: 1,
            ..DimTotals::default()
        }
    );
    assert_eq!(day.goals["/start"], side(0, 0));
    assert_eq!(day.rows.by_value["/start"].pageviews, 2);
}

#[test]
fn visit_dimension_counts_goal_events_inside_the_visits_of_the_row() {
    let day = fold_breakdown_goal_day(
        day_events(),
        "entry_path",
        AcceptedWindow::default(),
        &page_goal("/Done"),
    )
    .unwrap();
    // /Done was seen in v1's visit, which entered on /start.
    assert_eq!(day.goals["/start"], side(1, 1));
    assert_eq!(day.goals["/done"], side(0, 0));
}

#[test]
fn cut_keeps_full_day_identity_and_drops_later_goal_events() {
    let goal = page_goal("/Done");
    let day = fold_breakdown_goal_day(
        day_events(),
        "path",
        AcceptedWindow::before(Some(t(1))),
        &goal,
    )
    .unwrap();
    // e2 (/Done) is at the cut: not counted; v1 has not converted yet.
    assert_eq!(day.goals["/start"], side(0, 0));
    assert!(!day.goals.contains_key("/Done"));
    assert!(!day.rows.by_value.contains_key("/Done"));
}

#[test]
fn bots_and_diagnostic_events_are_outside_the_rows() {
    let mut bot = raw(Some(3), "pageview", t(5), t(5), "/Done", "b1");
    bot.device_type = DeviceType::Bot;
    let mut diagnostic = raw(Some(4), "pageview", t(6), t(6), "/Done", "d1");
    diagnostic.bill_class = BillClass::Diagnostic;
    let events = [day_events(), vec![bot, diagnostic]].concat();
    let day = fold_breakdown_goal_day(
        events,
        "path",
        AcceptedWindow::default(),
        &page_goal("/Done"),
    )
    .unwrap();
    assert_eq!(day.goals["/Done"], side(1, 1));
}

#[test]
fn visits_that_do_not_cover_the_events_fail_closed() {
    let events = day_events();
    let mut by_visitor: BTreeMap<u64, Vec<&RawEvent>> = BTreeMap::new();
    for event in &events {
        if let Some(visitor) = event.visitor_id {
            by_visitor.entry(visitor).or_default().push(event);
        }
    }
    assert_eq!(visit_runs(by_visitor, &[]).err(), Some(VisitMismatch));
}

#[test]
fn period_goal_fold_follows_the_breakdown_rows_and_search() {
    let days = vec![DayGoalRows::from([
        ("/a".to_owned(), side(2, 1)),
        ("/b".to_owned(), side(1, 1)),
        ("/zz".to_owned(), side(5, 0)),
        (OTHER_VALUE.to_owned(), side(4, 0)),
    ])];
    let shown = BTreeSet::from(["/a"]);
    let fold = fold_breakdown_goals(&days, &shown, None);
    assert_eq!(fold.rows["/a"], side(2, 1));
    assert_eq!(fold.other, side(10, 1));
    // With search the daily tail and non-matching values are out.
    let searched = fold_breakdown_goals(&days, &shown, Some("B"));
    assert_eq!(searched.other, side(1, 1));
}

fn metric<'a>(row: &'a Value, key: &str) -> &'a Value {
    row["metrics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["key"] == key)
        .unwrap_or_else(|| panic!("{key} in {row}"))
}

fn assembled(
    dimension: &str,
    goal: &GoalDimKey,
    limit: usize,
    compare: CompareMode,
    previous_days: Option<GoalSideDays>,
) -> Value {
    let day =
        fold_breakdown_goal_day(day_events(), dimension, AcceptedWindow::default(), goal).unwrap();
    breakdown_with_goal(
        BreakdownGoalQuery {
            form: GoalBreakdownForm {
                dimension,
                goal,
                compare,
                incomplete_baseline: false,
                matches_project_timezone: true,
            },
            limit: limit as u32,
            search: None,
        },
        GoalSideDays {
            days: vec![day],
            unavailable: false,
        },
        previous_days,
    )
}

fn previous_of(days: Vec<BreakdownGoalDay>) -> Option<GoalSideDays> {
    Some(GoalSideDays {
        days,
        unavailable: false,
    })
}

#[test]
fn rows_carry_conversion_then_goal_events_after_the_counters() {
    let out = assembled("path", &page_goal("/Done"), 10, CompareMode::None, None);
    let rows = out["rows"].as_array().unwrap();
    let done = rows.iter().find(|r| r["value"] == "/Done").unwrap();
    let keys: Vec<&str> = done["metrics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["key"].as_str().unwrap())
        .collect();
    assert_eq!(
        keys,
        [
            "visitors",
            "visits",
            "pageviews",
            "events",
            "bounce_rate",
            "time_on_page",
            "conversion_rate",
            "goal_events"
        ]
    );
    let conversion = metric(done, "conversion_rate");
    assert_eq!(
        (
            conversion["numerator"].clone(),
            conversion["denominator"].clone()
        ),
        (json!(1), json!(1))
    );
    assert_eq!(metric(done, "goal_events")["value"], 1);
    // The null row of the server event: events 0, ranked last by its key.
    let null = rows.iter().find(|r| r["value"].is_null()).unwrap();
    assert_eq!(metric(null, "events")["value"], 0);
    assert_eq!(metric(null, "conversion_rate")["reason"], "no_denominator");
}

#[test]
fn server_goal_has_no_conversion_in_any_row() {
    let out = assembled(
        "entry_path",
        &server_goal("signup"),
        10,
        CompareMode::None,
        None,
    );
    for row in out["rows"].as_array().unwrap() {
        assert_eq!(
            metric(row, "conversion_rate")["reason"],
            "no_visitor_identity"
        );
    }
    let null = out["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["value"].is_null())
        .unwrap();
    assert_eq!(metric(null, "goal_events")["value"], 1);
}

#[test]
fn other_of_an_event_dimension_keeps_goal_events_without_conversion() {
    // limit 1: /Done (2 events incl. rank) shown… everything else in other.
    let out = assembled(
        "path",
        &page_goal("/Done"),
        1,
        CompareMode::PreviousPeriod,
        previous_of(vec![]),
    );
    let other = &out["other"];
    let conversion = metric(other, "conversion_rate");
    assert!(conversion["value"].is_null());
    assert_eq!(conversion["reason"], "not_available_for_other");
    assert_eq!(conversion["previous_reason"], "not_available_for_other");
    assert_eq!(conversion["change_reason"], "no_value");
    let events = metric(other, "goal_events");
    assert!(events.get("reason").is_none(), "{events}");
}

#[test]
fn other_of_a_visit_dimension_converts_and_compares() {
    let previous = fold_breakdown_goal_day(
        day_events(),
        "entry_path",
        AcceptedWindow::default(),
        &page_goal("/Done"),
    )
    .unwrap();
    let out = assembled(
        "entry_path",
        &page_goal("/Done"),
        1,
        CompareMode::PreviousPeriod,
        previous_of(vec![previous]),
    );
    // Shown: /start (3 events). Other: /done (v2) and the null server row.
    assert_eq!(out["rows"][0]["value"], "/start");
    let conversion = metric(&out["other"], "conversion_rate");
    assert_eq!(conversion["numerator"], 0);
    assert_eq!(conversion["denominator"], 1);
    assert_eq!(conversion["previous_denominator"], 1);
    let shown = metric(&out["rows"][0], "goal_events");
    assert_eq!(
        (shown["value"].clone(), shown["previous"].clone()),
        (json!(1), json!(1))
    );
}

/// A browser event without a visitor: its own referrer source.
fn anonymous_pageview(path: &str, referrer_source: &str, minute: i64, id: &str) -> RawEvent {
    let mut event = raw(None, "pageview", t(minute), t(minute), path, id);
    event.referrer_source = referrer_source.into();
    event
}

#[test]
fn browser_events_without_visitor_count_in_their_own_row_of_a_visit_dimension() {
    let mut events = day_events();
    events.push(anonymous_pageview("/Done", "google", 4, "a1"));
    let mut custom = anonymous_pageview("", "google", 5, "a2");
    custom.name = "click".into();
    events.push(custom);
    let day = fold_breakdown_goal_day(
        events,
        "referrer_source",
        AcceptedWindow::default(),
        &page_goal("/Done"),
    )
    .unwrap();
    // pageviews and events like the overview's (metrics.md «Популяции»);
    // no visits or visitors without a visitor.
    assert_eq!(
        day.rows.by_value["google"],
        DimTotals {
            pageviews: 1,
            events: 1,
            ..DimTotals::default()
        }
    );
    assert_eq!(day.goals["google"], side(1, 0));
    // The server signup only ranks the null row of the visits.
    assert_eq!(day.rows.by_value[""].rank_only_events, 1);
    assert_eq!(day.rows.by_value[""].pageviews, 3);
}

#[test]
fn a_report_interval_window_counts_only_its_events_with_full_day_identity() {
    let window = AcceptedWindow {
        from: Some(t(1)),
        before: Some(t(3)),
    };
    let day = fold_breakdown_goal_day(day_events(), "path", window, &page_goal("/Done")).unwrap();
    // e2 /Done and e3 /done lie in [t1, t3); e1 /start and the server e4 do not.
    assert_eq!(day.goals["/Done"], side(1, 1));
    assert_eq!(day.rows.by_value["/done"].pageviews, 1);
    assert!(!day.rows.by_value.contains_key("/start"));
    assert!(!day.goals.contains_key(""));
}

#[test]
fn a_previous_side_in_a_gap_is_data_unavailable_in_every_metric() {
    let out = assembled(
        "path",
        &page_goal("/Done"),
        10,
        CompareMode::PreviousPeriod,
        Some(GoalSideDays {
            days: Vec::new(),
            unavailable: true,
        }),
    );
    let done = out["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["value"] == "/Done")
        .unwrap();
    for key in ["visitors", "pageviews", "conversion_rate", "goal_events"] {
        let metric = metric(done, key);
        assert!(metric["previous"].is_null(), "{key}: {metric}");
        assert_eq!(
            metric["previous_reason"], "data_unavailable",
            "{key}: {metric}"
        );
    }
}

fn facts_of(days: &[(u32, u64)]) -> BTreeMap<chrono::NaiveDate, DayFacts> {
    days.iter()
        .map(|(day, events)| {
            let marker = crate::routing::AggDayMarker {
                metrics_v: 1,
                source: SourceCursor {
                    epoch: 1,
                    txid: 1,
                    seq: 1,
                },
                events: *events,
            };
            (
                chrono::NaiveDate::from_ymd_opt(2026, 11, *day).unwrap(),
                DayFacts {
                    marker: Some(marker),
                    max_dirty: None,
                },
            )
        })
        .collect()
}

fn day_request(day: u32, compare: CompareMode) -> (ReportRequest, crate::period::Period) {
    let date = chrono::NaiveDate::from_ymd_opt(2026, 11, day).unwrap();
    let period = crate::period::Period {
        from: date,
        to: date,
    };
    let req = ReportRequest {
        period,
        report_timezone: "Etc/UTC",
        report_tz: chrono_tz::Etc::UTC,
        matches_project_timezone: true,
        compare,
        now: t(0),
    };
    (req, period)
}

#[test]
fn the_raw_budget_counts_both_sides_before_any_raw_read() {
    let (req, period) = day_request(9, CompareMode::PreviousPeriod);
    let current_facts = facts_of(&[(9, 12_000_000)]);
    let previous_facts = facts_of(&[(8, 12_000_000)]);
    let plan = plan_period(period, None, &current_facts);
    let previous = crate::compare::previous_period(period, req.report_tz, req.now, None).unwrap();
    // Each side alone is within 20M rows; together they are not.
    let alone = plan_goal_previous(&req, (&plan, &current_facts), None, Floors::default());
    assert!(alone.is_ok());
    let both = plan_goal_previous(
        &req,
        (&plan, &current_facts),
        Some((previous.clone(), &previous_facts)),
        Floors::default(),
    );
    assert_eq!(both.err().map(|e| e.code()), Some("range_too_large"));
    // A refused comparison is not read, so it is not budgeted either.
    let floors = Floors {
        agg: None,
        raw: chrono::NaiveDate::from_ymd_opt(2026, 11, 9),
    };
    let refused = plan_goal_previous(
        &req,
        (&plan, &current_facts),
        Some((previous, &previous_facts)),
        floors,
    )
    .unwrap();
    assert!(matches!(refused, GoalPrevious::Refused(ref e) if e["code"] == "raw_not_retained"));
}

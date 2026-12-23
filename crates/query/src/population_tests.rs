use super::*;
use crate::filter::ReportFilter;
use crate::goals::goal_dim_key;
use crate::golden_harness::{raw, raw_server};
use chrono::TimeZone;
use metrilark_metrics::Unfiltered;
use serde_json::json;

fn at(hour: u32, minute: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 11, hour, minute, 0).unwrap()
}

fn filter(expressions: &[&str]) -> ReportFilter {
    let owned: Vec<String> = expressions.iter().map(|e| (*e).to_owned()).collect();
    ReportFilter::parse(&owned).expect("filter")
}

fn day() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 11, 11).unwrap()
}

/// Visitor 1: /match then signup; visitor 2: /other then signup; a server
/// signup.
fn events() -> Vec<RawEvent> {
    vec![
        raw(Some(1), "pageview", at(10, 0), at(10, 0), "/match", "e1"),
        raw(Some(1), "signup", at(10, 1), at(10, 1), "/match", "e2"),
        raw(Some(2), "pageview", at(11, 0), at(11, 0), "/other", "e3"),
        raw(Some(2), "signup", at(11, 1), at(11, 1), "/other", "e4"),
        raw_server("signup", at(12, 0), "e5"),
    ]
}

fn signup() -> GoalDimKey {
    goal_dim_key(&json!({"type": "event", "name": "signup"})).expect("goal")
}

#[test]
fn side_counts_the_goal_among_filtered_events_and_converted_visitor_days() {
    let events = events();
    let (totals, cells) = population_day_side(
        &events,
        DayCut::default(),
        &filter(&["path:is:/match"]),
        &[signup(), signup()],
        day(),
    );
    assert_eq!(totals.pageviews, 1);
    assert_eq!(totals.events, 1);
    assert_eq!(totals.visitors, 1);
    // One cell per goal key, in the counter the goal reads.
    assert_eq!(cells.len(), 1);
    assert_eq!(cells[0].events, 1);
    assert_eq!(cells[0].pageviews, 0);
    assert_eq!(cells[0].visitor_days, 1);
}

#[test]
fn side_with_a_negative_filter_drops_the_whole_visitor_day() {
    let events = events();
    let (totals, cells) = population_day_side(
        &events,
        DayCut::default(),
        &filter(&["path:is_not:/match"]),
        &[signup()],
        day(),
    );
    // e3, e4 and the server signup pass; visitor 1 is excluded whole.
    assert_eq!(totals.pageviews, 1);
    assert_eq!(totals.events, 1);
    assert_eq!(totals.server_events, 1);
    assert_eq!(totals.visitors, 1);
    assert_eq!(cells[0].events, 1);
    assert_eq!(cells[0].visitor_days, 1);
}

#[test]
fn breakdown_rows_carry_the_filter_and_the_goal_by_row() {
    let events = events();
    let goal = signup();
    let (rows, goals) = population_day_dim(
        &events,
        DayCut::default(),
        &filter(&["name:is:pageview"]),
        "path",
        Some(&goal),
    );
    assert_eq!(rows.by_value["/match"].pageviews, 1);
    assert_eq!(rows.by_value["/match"].events, 0);
    assert_eq!(rows.by_value["/other"].visitor_days, 1);
    // Only pageviews pass, so no goal event is counted, yet the accepted
    // visitor-day converted.
    assert_eq!(goals["/match"].goal_events, 0);
    assert_eq!(goals["/match"].converted_visitor_days, 1);
    assert!(!rows.has_daily_other());
}

#[test]
fn unfiltered_breakdown_goal_rows_equal_the_goal_cells() {
    let events = events();
    let goal = signup();
    let (_, goals) =
        population_day_dim(&events, DayCut::default(), &Unfiltered, "name", Some(&goal));
    // A browser goal: the server signup is not one of its events.
    assert_eq!(goals["signup"].goal_events, 2);
    assert_eq!(goals["signup"].converted_visitor_days, 2);
}

#[test]
fn a_series_day_has_buckets_windows_and_a_filtered_goal() {
    let events = events();
    let goal = signup();
    let series = population_series_day(
        &events,
        None,
        &filter(&["path:is:/other"]),
        &[(at(10, 0), at(11, 0)), (at(11, 0), at(12, 0))],
        Some(&goal),
    );
    assert_eq!(series.totals.visits, 1);
    assert_eq!(series.goal.goal_events, 1);
    assert_eq!(series.buckets[&at(11, 0)].visits, 1);
    assert_eq!(series.windows[0].0.visitors, 0);
    assert_eq!(series.windows[1].0.visitors, 1);
    assert_eq!(series.windows[1].1.converted_visitor_days, 1);
}

#[test]
fn funnel_visitors_are_the_accepted_visitor_days() {
    let events = events();
    assert_eq!(
        population_visitors(&events, None, &filter(&["path:is_not:/match"])),
        BTreeSet::from([2])
    );
    assert_eq!(
        population_visitors(&events, Some(at(10, 30)), &Unfiltered),
        BTreeSet::from([1])
    );
}

/// 3-10 S10d: a click on the goal's page does not convert a pageview goal —
/// on F's cells (aggregates and raw days) and on the population alike.
#[test]
fn a_pageview_goal_converts_only_visitor_days_with_its_pageview() {
    let events = vec![
        raw(Some(1), "pageview", at(10, 0), at(10, 0), "/", "e1"),
        raw(Some(1), "click", at(10, 1), at(10, 1), "/pricing", "e2"),
        raw(Some(2), "pageview", at(11, 0), at(11, 0), "/pricing", "e3"),
    ];
    let goal = goal_dim_key(&json!({"type": "pageview", "path": "/pricing"})).expect("goal");
    let built = metrilark_metrics::build_day(
        &events,
        metrilark_metrics::SourceCursor {
            epoch: 1,
            txid: 1,
            seq: 1,
        },
        at(23, 0),
    );
    let from_f = crate::timeseries::built_goal(&built.agg_dim, &goal);
    assert_eq!(from_f.goal_events, 1);
    assert_eq!(from_f.converted_visitor_days, 1);

    let (_, cells) = population_day_side(
        &events,
        DayCut::default(),
        &Unfiltered,
        std::slice::from_ref(&goal),
        day(),
    );
    let from_population = crate::goals::fold_goal_side(&cells, &goal, &[day()], false);
    assert_eq!(from_population, from_f);
}

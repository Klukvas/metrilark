use super::*;
use crate::filter::ReportFilter;
use crate::golden_harness::raw;
use crate::population::{DayCut, population_day_side};
use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use metrilark_metrics::{AggDimRow, RawEvent, SourceCursor, build_day};

fn filter(expressions: &[&str]) -> ReportFilter {
    let owned: Vec<String> = expressions.iter().map(|e| (*e).to_owned()).collect();
    ReportFilter::parse(&owned).expect("valid filter")
}

fn form(expression: &str) -> AggregateFilter {
    filter(&[expression])
        .aggregate_form()
        .expect("aggregate form")
}

fn at(second: i64) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 11, 8, 0, 0).unwrap() + Duration::seconds(second)
}

fn date() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 11, 11).unwrap()
}

/// `visitors` pageviews with `prop:x` = `x<i>` (i < `distinct`), each its
/// own visitor, and one more pageview with `x` = `v`.
fn day_with_values(visitors: u64, distinct: u64) -> Vec<RawEvent> {
    let event = |index: u64, value: String| {
        let mut event = raw(
            Some(index + 1),
            "pageview",
            at(index as i64 / 10),
            at(index as i64 / 10),
            "/",
            &format!("e{index}"),
        );
        event.properties = [("x".to_owned(), value)].into();
        event
    };
    (0..visitors)
        .map(|index| event(index, format!("x{}", index % distinct)))
        .chain([event(visitors, "v".to_owned())])
        .collect()
}

/// The day's answer as the overview reads it from aggregates, if it can.
fn from_aggregates(events: &[RawEvent], form: &AggregateFilter) -> Option<DayTotals> {
    let built = build_day(
        events,
        SourceCursor {
            epoch: 1,
            txid: 1,
            seq: 1,
        },
        at(0),
    );
    let day = built
        .agg_day
        .as_ref()
        .map(DayTotals::from_agg_day)
        .unwrap_or_default();
    let rows = built
        .agg_dim
        .iter()
        .filter(|row| row.dimension == form.dimension)
        .map(|row: &AggDimRow| {
            let counters = DimCellCounters {
                events: row.events,
                pageviews: row.pageviews,
                visits: row.visits,
                visit_pageviews: row.visit_pageviews,
                bounces: row.bounces,
                duration_us: row.duration_us,
                visitor_days: row.visitor_days,
            };
            (row.value.as_str(), row.source_class, counters)
        });
    form.aggregate_day(day, form.dim_day(rows))
}

fn from_raw(events: &[RawEvent], expression: &str) -> DayTotals {
    let cut = DayCut::project_day(None);
    population_day_side(events, cut, &filter(&[expression]), &[], date()).0
}

#[test]
fn a_named_value_reads_aggregates_equal_to_raw() {
    let events = day_with_values(20, 5);
    for expression in ["prop:x:is:v", "prop:x:is_not:v"] {
        assert_eq!(
            from_aggregates(&events, &form(expression)),
            Some(from_raw(&events, expression)),
            "{expression}"
        );
    }
}

/// S9-10: a key over the daily cardinality limit has no `agg_dim_daily`
/// row, so the day reads raw instead of answering 0 for `is` and the whole
/// day for `is_not`; raw gives the counts the key really has.
#[test]
fn a_key_over_the_cardinality_limit_reads_raw() {
    let events = day_with_values(100_001, 100_001);
    for expression in ["prop:x:is:v", "prop:x:is_not:v"] {
        assert_eq!(
            from_aggregates(&events, &form(expression)),
            None,
            "{expression}"
        );
    }
    assert_eq!(from_raw(&events, "prop:x:is:v").pageviews, 1);
    assert_eq!(from_raw(&events, "prop:x:is_not:v").pageviews, 100_001);
}

#[test]
fn a_folded_tail_or_an_absent_key_reads_raw() {
    let day = DayTotals {
        pageviews: 3,
        ..DayTotals::default()
    };
    let folded = DimDay {
        has_rows: true,
        folded: true,
        value: DayTotals::default(),
    };
    assert_eq!(form("browser:is:Chrome").aggregate_day(day, folded), None);
    assert_eq!(
        form("prop:x:is:v").aggregate_day(day, DimDay::default()),
        None
    );
    assert_eq!(
        form("browser:is:Chrome").aggregate_day(day, DimDay::default()),
        Some(DayTotals::default()),
        "an event dimension always has rows on a day with events"
    );
    assert_eq!(
        form("prop:x:is_not:v").aggregate_day(DayTotals::default(), DimDay::default()),
        Some(DayTotals::default()),
        "an empty day needs no raw"
    );
}

#[test]
fn only_one_exact_value_has_an_aggregate_form() {
    let negated = form("browser:is_not:Chrome");
    assert_eq!(
        (
            negated.dimension.as_str(),
            negated.value.as_str(),
            negated.negated
        ),
        ("browser", "Chrome", true)
    );
    for expressions in [
        &["browser:is:a", "browser:is:b"][..],
        &["browser:contains:a"],
        &["browser:is:a", "os:is:b"],
    ] {
        assert_eq!(
            filter(expressions).aggregate_form(),
            None,
            "{expressions:?}"
        );
    }
    let day = DayTotals {
        visitors: 5,
        visits: 6,
        pageviews: 9,
        ..Default::default()
    };
    let cell = DayTotals {
        visitors: 2,
        visits: 2,
        pageviews: 3,
        ..Default::default()
    };
    assert_eq!(negated.day_totals(day, cell).visits, 4);
    assert_eq!(form("browser:is:Chrome").day_totals(day, cell), cell);
}

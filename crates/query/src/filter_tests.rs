use super::*;
use crate::golden_harness::raw;
use chrono::{DateTime, TimeZone, Utc};
use metrilark_metrics::{DayPopulation, PopulationWindow, RawEvent, RowRule};

fn filter(expressions: &[&str]) -> ReportFilter {
    let owned: Vec<String> = expressions.iter().map(|e| (*e).to_owned()).collect();
    ReportFilter::parse(&owned).expect("valid filter")
}

fn at(minute: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 11, 10, minute, 0).unwrap()
}

/// Golden 42: two permutations of ten expressions give the same four groups.
#[test]
fn groups_are_canonical_whatever_the_order() {
    let expressions = [
        "prop:variant:is:%C3%A9",
        "prop:variant:is:a",
        "prop:variant:is:%41",
        "path:contains:%2F",
        "name:is:pageview",
        "prop:variant:is:e%CC%81",
        "prop:variant:is:A",
        "prop:variant:is_not:z",
        "path:contains:/",
        "name:is:pageview",
    ];
    let mut reversed = expressions;
    reversed.reverse();
    let expected = serde_json::json!([
        {"dimension": "name", "op": "is", "values": ["pageview"], "scope": "event"},
        {"dimension": "path", "op": "contains", "values": ["/"], "scope": "event"},
        {"dimension": "prop:variant", "op": "is", "values": ["A", "a", "e\u{301}", "\u{e9}"], "scope": "event"},
        {"dimension": "prop:variant", "op": "is_not", "values": ["z"], "scope": "event"},
    ]);
    assert_eq!(filter(&expressions).to_json(), expected);
    assert_eq!(filter(&reversed).to_json(), expected);
}

#[test]
fn visit_dimensions_have_visit_scope_and_values_keep_colons() {
    let parsed = filter(&["utm_source:is:a%3Ab", "referrer_host:contains:x:y"]);
    assert_eq!(
        parsed.to_json(),
        serde_json::json!([
            {"dimension": "referrer_host", "op": "contains", "values": ["x:y"], "scope": "visit"},
            {"dimension": "utm_source", "op": "is", "values": ["a:b"], "scope": "visit"},
        ])
    );
}

#[test]
fn malformed_expressions_name_their_index() {
    let cases = [
        "country:is:x",
        "path:equals:x",
        "path:is:",
        "path:is",
        "prop:Bad:is:x",
        "prop:is:x",
        "path:is:%FF",
        "path:is:a\nb",
    ];
    for case in cases {
        let expressions = vec!["name:is:pageview".to_owned(), case.to_owned()];
        assert_eq!(
            ReportFilter::parse(&expressions),
            Err(InvalidFilter { index: 1 }),
            "{case}"
        );
    }
    let long = format!("path:is:{}", "%41".repeat(MAX_VALUE_BYTES + 1));
    assert_eq!(
        ReportFilter::parse(&[long]),
        Err(InvalidFilter { index: 0 })
    );
}

#[test]
fn plus_and_broken_escapes_stay_literal() {
    let parsed = filter(&["prop:v:is:1e%2B21", "prop:v:is:a+b", "prop:v:is:100%"]);
    assert_eq!(parsed.groups()[0].values, ["100%", "1e+21", "a+b"]);
}

fn with_prop(mut e: RawEvent, key: &str, value: &str) -> RawEvent {
    e.properties.insert(key.into(), value.into());
    e
}

fn pageviews(events: &[RawEvent], expressions: &[&str]) -> u64 {
    let report_filter = filter(expressions);
    let population = DayPopulation::new(events, None, &report_filter);
    population
        .fold(PopulationWindow::default(), &RowRule::one(), &[])
        .cells
        .get("")
        .map_or(0, |cell| cell.pageviews)
}

#[test]
fn operators_match_as_the_contract_says() {
    let events = vec![
        with_prop(
            raw(Some(1), "pageview", at(0), at(0), "/Pricing", "e1"),
            "plan",
            "Pro",
        ),
        raw(Some(2), "pageview", at(1), at(1), "/docs", "e2"),
    ];
    // `is` is exact and an OR over values.
    assert_eq!(pageviews(&events, &["path:is:/pricing"]), 0);
    assert_eq!(
        pageviews(&events, &["path:is:/Pricing", "path:is:/docs"]),
        2
    );
    // `contains` ignores case.
    assert_eq!(pageviews(&events, &["path:contains:PRIC"]), 1);
    // Null never matches a positive group and always passes a negative one.
    assert_eq!(pageviews(&events, &["prop:plan:contains:p"]), 1);
    assert_eq!(pageviews(&events, &["prop:plan:is_not:Pro"]), 1);
    assert_eq!(pageviews(&events, &["prop:plan:not_contains:x"]), 2);
    // Groups are AND.
    assert_eq!(
        pageviews(&events, &["path:contains:/", "prop:plan:is:Pro"]),
        1
    );
}

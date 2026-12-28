//! Decision S7-11: a raw day counted in ClickHouse folds to what F builds
//! from the same rows. `clickhouse_counts` restates the two templates
//! (`portfolio_raw_totals.ch.sql`, `portfolio_raw_goal.ch.sql`) row by row;
//! the live test of the API checks the templates against it.

use super::*;
use crate::goal_rows::GoalSpec;
use crate::goals::goal_dim_key;
use chrono::TimeZone;
use metrilark_metrics::{
    BillClass, DayTotals, DeviceType, RawEvent, SourceClass, event_dim_value, is_metric_event,
};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

fn date() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 11, 12).expect("date")
}

fn event(n: usize, name: &str, path: &str, visitor: Option<u64>) -> RawEvent {
    let at =
        Utc.with_ymd_and_hms(2026, 11, 12, 10, 0, 0).unwrap() + chrono::Duration::seconds(n as i64);
    RawEvent {
        organization_id: Default::default(),
        project_id: Default::default(),
        environment_id: Default::default(),
        generation: 1,
        source_class: SourceClass::PublicBrowser,
        event_id: format!("e{n}"),
        accepted_at: at,
        analytic_date: date(),
        project_tz: "Etc/UTC".into(),
        batch_index: 0,
        journal_txid: 1,
        journal_seq: n as i64,
        ver: 1,
        mapping_v: 1,
        schema_version: 1,
        cleaner_version: 1,
        config_version: 1,
        visitor_id: visitor,
        name: name.into(),
        occurred_at: at,
        t_raw: at,
        late: false,
        clock_skew: false,
        host: "example.com".into(),
        path: path.into(),
        referrer_host: String::new(),
        referrer_source: String::new(),
        utm_source: String::new(),
        utm_medium: String::new(),
        utm_campaign: String::new(),
        utm_term: String::new(),
        utm_content: String::new(),
        r#ref: String::new(),
        browser: String::new(),
        os: String::new(),
        browser_major: 0,
        os_major: 0,
        device_type: DeviceType::Desktop,
        properties: Default::default(),
        redacted_rules: Default::default(),
        redacted_keys: Default::default(),
        removed_keys: Vec::new(),
        has_business_key: false,
        bill_class: BillClass::Billable,
        pageview_id: String::new(),
        engaged_ms: 0,
    }
}

fn server(n: usize, name: &str, path: &str) -> RawEvent {
    RawEvent {
        source_class: SourceClass::TrustedServer,
        device_type: DeviceType::Unknown,
        ..event(n, name, path, None)
    }
}

fn goal(matcher: serde_json::Value) -> GoalSpec {
    GoalSpec {
        goal_id: "goal_x".into(),
        name: String::new(),
        key: goal_dim_key(&matcher).expect("goal"),
    }
}

fn is_browser(e: &RawEvent) -> bool {
    e.source_class == SourceClass::PublicBrowser
}

/// What the two templates return for these rows.
fn clickhouse_counts(events: &[RawEvent], spec: &GoalSpec) -> (DayTotals, GoalValueCounts) {
    let metric: Vec<&RawEvent> = events.iter().filter(|e| is_metric_event(e)).collect();
    let browser = |e: &&&RawEvent| is_browser(e);
    let totals = DayTotals {
        visitors: metric
            .iter()
            .filter(browser)
            .filter_map(|e| e.visitor_id)
            .collect::<BTreeSet<_>>()
            .len() as u64,
        pageviews: metric
            .iter()
            .filter(browser)
            .filter(|e| e.name == "pageview")
            .count() as u64,
        events: metric
            .iter()
            .filter(browser)
            .filter(|e| e.name != "pageview")
            .count() as u64,
        server_events: metric.iter().filter(|e| !is_browser(e)).count() as u64,
        ..DayTotals::default()
    };
    let value = |e: &RawEvent| event_dim_value(e, spec.key.dimension).expect("event dimension");
    let mut per_value: BTreeMap<String, u64> = BTreeMap::new();
    for e in &metric {
        *per_value.entry(value(e)).or_default() += 1;
    }
    let goal_value = &spec.key.value;
    let goal_count = per_value.get(goal_value).copied().unwrap_or(0);
    let ranked_before = per_value
        .iter()
        .filter(|(v, c)| {
            **c > goal_count
                || (**c == goal_count
                    && !v.is_empty()
                    && (goal_value.is_empty() || *v < goal_value))
        })
        .count() as u64;
    let of_goal: Vec<&&RawEvent> = metric.iter().filter(|e| &value(e) == goal_value).collect();
    let counts = GoalValueCounts {
        value_events: goal_count,
        ranked_before,
        browser_pageviews: of_goal
            .iter()
            .filter(|e| is_browser(e) && e.name == "pageview")
            .count() as u64,
        browser_events: of_goal
            .iter()
            .filter(|e| is_browser(e) && e.name != "pageview")
            .count() as u64,
        server_events: of_goal.iter().filter(|e| !is_browser(e)).count() as u64,
        visitor_days: of_goal
            .iter()
            .filter(|e| is_browser(e))
            .filter_map(|e| e.visitor_id)
            .collect::<BTreeSet<_>>()
            .len() as u64,
        pageview_visitor_days: of_goal
            .iter()
            .filter(|e| is_browser(e) && e.name == "pageview")
            .filter_map(|e| e.visitor_id)
            .collect::<BTreeSet<_>>()
            .len() as u64,
    };
    (totals, counts)
}

/// The portfolio's part of a fold: four counters and the goal cells.
fn shown(fold: &DayFold) -> (u64, u64, u64, u64, Vec<crate::goals::GoalDimCell>) {
    let t = fold.totals;
    (
        t.visitors,
        t.pageviews,
        t.events,
        t.server_events,
        fold.goal_cells.clone(),
    )
}

fn assert_same_fold(events: &[RawEvent], spec: &GoalSpec) {
    let now = Utc.with_ymd_and_hms(2026, 11, 12, 12, 0, 0).unwrap();
    let by_f = day_fold_of_events(events, Some(spec), now);
    let (totals, counts) = clickhouse_counts(events, spec);
    let by_counts = day_fold_of_counts(date(), totals, Some((spec, counts)));
    assert_eq!(shown(&by_counts), shown(&by_f), "{:?}", spec.key);
}

fn mixed_day() -> Vec<RawEvent> {
    let mut bot = event(5, "pageview", "/a", Some(9));
    bot.device_type = DeviceType::Bot;
    let mut diagnostic = event(6, "pageview", "/a", Some(9));
    diagnostic.bill_class = BillClass::Diagnostic;
    vec![
        event(1, "pageview", "/a", Some(7)),
        event(2, "pageview", "/a", Some(7)),
        event(3, "signup", "/a", Some(8)),
        event(4, "pageview", "/b", None),
        bot,
        diagnostic,
        server(7, "paid", "/a"),
        server(8, "signup", ""),
        event(9, "signup", "/c", Some(7)),
    ]
}

#[test]
fn counts_fold_like_f_for_every_goal_kind() {
    let events = mixed_day();
    for matcher in [
        json!({"type": "pageview", "path": "/a"}),
        json!({"type": "pageview", "path": "/b"}),
        json!({"type": "pageview", "path": "/missing"}),
        json!({"type": "event", "name": "signup"}),
        json!({"type": "event", "name": "signup", "source_class": "trusted_server"}),
        json!({"type": "event", "name": "paid", "source_class": "trusted_server"}),
        json!({"type": "event", "name": "paid"}),
    ] {
        assert_same_fold(&events, &goal(matcher));
    }
}

/// Past the `name` cap F folds the goal into `(other)`: ties go by bytes,
/// so the same count keeps a value that sorts first and loses one that
/// sorts last.
#[test]
fn counts_fold_like_f_at_the_cap() {
    let cap = metrilark_metrics::dim_cap("name");
    let mut events = Vec::new();
    for i in 0..cap {
        let name = format!("n{i:05}");
        events.push(event(2 * i, &name, "/", Some(1)));
        events.push(event(2 * i + 1, &name, "/", Some(1)));
    }
    let mut first = events.clone();
    first.push(event(3 * cap, "a_first", "/", Some(2)));
    first.push(event(3 * cap + 1, "a_first", "/", Some(3)));
    let kept = goal(json!({"type": "event", "name": "a_first"}));
    assert_same_fold(&first, &kept);
    let mut last = events;
    last.push(event(3 * cap, "z_last", "/", Some(2)));
    last.push(event(3 * cap + 1, "z_last", "/", Some(3)));
    let folded = goal(json!({"type": "event", "name": "z_last"}));
    assert_same_fold(&last, &folded);
    let (_, counts) = clickhouse_counts(&last, &folded);
    assert_eq!(counts.ranked_before, cap as u64);
    assert!(
        day_fold_of_counts(date(), DayTotals::default(), Some((&folded, counts)))
            .goal_cells
            .is_empty()
    );
}

//! The engagement cases of `docs/contracts/fixtures/engagement/` (ADR-0011)
//! through the worker: journal record → `map_journal_event` → `events_raw`
//! rows → the day builder's aggregates, against the hand-written
//! `expected.time_on_page`. The reference model checks the same files.

use super::compute::{build_day, to_metric_event};
use super::plan::SourceCursor;
use crate::builder::{AggDimRow, DayBuild};
use crate::mapping::{
    BillClass, CURRENT_MAPPING_V, DeviceType, EnvKind, JournalEvent, MappedRow, RawEvent,
    RawTarget, SourceClass, map_journal_event,
};
use crate::write::DirtyDays;
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_ingestion::time::TimezoneHistory;
use metrilark_metrics::{
    DayEvent, DayPopulation, Engagement, PopulationCell, PopulationFilter, PopulationWindow,
    RawEvent as MetricEvent, RowRule,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

const CASES: usize = 14;
const SOURCE: SourceCursor = SourceCursor {
    epoch: 1,
    txid: 9,
    seq: 9,
};

fn cases() -> Vec<(String, Value)> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/contracts/fixtures/engagement");
    let mut paths: Vec<_> = std::fs::read_dir(dir)
        .expect("engagement cases")
        .map(|entry| entry.expect("entry").path())
        .collect();
    paths.sort();
    assert_eq!(paths.len(), CASES);
    paths
        .into_iter()
        .map(|path| {
            let text = std::fs::read_to_string(&path).expect("case");
            let name = path.file_stem().expect("name").to_string_lossy();
            (
                name.into_owned(),
                serde_json::from_str(&text).expect("JSON"),
            )
        })
        .collect()
}

fn text<'a>(value: &'a Value, field: &str) -> &'a str {
    value[field]
        .as_str()
        .unwrap_or_else(|| panic!("{field} of {value}"))
}

fn instant(value: &Value, field: &str) -> DateTime<Utc> {
    text(value, field).parse().expect("instant")
}

fn day(value: &Value, field: &str) -> NaiveDate {
    text(value, field).parse().expect("date")
}

/// The path and the `utm_source` of a fixture URL, which has nothing else.
fn url(body: &Value) -> Value {
    let Some(url) = body["url"].as_str() else {
        return Value::Null;
    };
    let rest = url.strip_prefix("https://example.com").expect("host");
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    json!({
        "host": "example.com",
        "path": path,
        "utm_source": query.strip_prefix("utm_source="),
    })
}

/// The payload format 1 ingestion writes; `engagement_cases_are_ingested_…`
/// of the ingestion crate holds the other end.
fn payload(input: &Value, visitor: Option<u64>, zone: &str, day_start: DateTime<Utc>) -> Vec<u8> {
    let body = &input["body"];
    let mut payload = json!({
        "name": body["name"],
        "occurred_at": instant(body, "occurred_at").timestamp_millis(),
        "url": url(body),
        "properties": {},
        "visitor_id": visitor,
        "device_type": input["device_type"].as_str().unwrap_or("desktop"),
        "project_tz": zone,
        "day_start": day_start,
        "config_version": 1,
        "redacted_rules": {},
        "redacted_keys": {},
        "removed_keys": [],
    });
    for field in ["pageview_id", "engaged_ms"] {
        if let Some(value) = body.get(field) {
            payload[field] = value.clone();
        }
    }
    serde_json::to_vec(&payload).expect("payload")
}

/// The accepted inputs of a case as the worker maps them.
fn mapped(case: &Value) -> Vec<MappedRow> {
    let project = &case["project"];
    let zone = text(project, "timezone");
    let history = TimezoneHistory::from_switches(zone.parse().expect("zone"), Vec::new());
    let mut visitors: BTreeMap<String, u64> = BTreeMap::new();
    let uuid = |value: &Value, field: &str| -> Uuid { text(value, field).parse().expect("UUID") };
    let inputs = case["inputs"].as_array().expect("inputs");
    let answers = case["expected"]["ingest"].as_array().expect("ingest");
    inputs
        .iter()
        .zip(answers)
        .zip(1_i64..)
        .filter(|((_, answer), _)| answer["results"][0]["status"] == "accepted")
        .map(|((input, _), seq)| {
            let accepted_at = instant(input, "received_at");
            let analytic_date = history.analytic_date_at(accepted_at);
            let visitor = input["visitor"].as_str().map(|alias| {
                let next = visitors.len() as u64 + 1;
                *visitors.entry(alias.to_owned()).or_insert(next)
            });
            let signal = input["body"]["pageview_id"].is_string();
            let environment = text(input, "environment");
            let payload = payload(
                input,
                visitor,
                zone,
                history.day_start(analytic_date).expect("day start"),
            );
            let event = JournalEvent {
                organization_id: uuid(project, "organization_id"),
                project_id: uuid(project, "project_id"),
                environment_id: uuid(&project["environments"], environment),
                generation: 1,
                source_class: match text(input, "source_class") {
                    "public_browser" => SourceClass::PublicBrowser,
                    _ => SourceClass::TrustedServer,
                },
                event_id: text(&input["body"], "event_id"),
                accepted_at,
                analytic_date,
                batch_index: 0,
                journal_epoch: 1,
                journal_txid: 1,
                journal_seq: seq,
                schema_version: 1,
                cleaner_version: 1,
                payload_format: 1,
                late: false,
                clock_skew: false,
                has_business_key: false,
                env_kind: match environment {
                    "production" => EnvKind::Production,
                    _ => EnvKind::Staging,
                },
                bill_class: match (signal, input["device_type"].as_str()) {
                    (true, _) => BillClass::Diagnostic,
                    (_, Some("bot")) => BillClass::Bot,
                    _ => BillClass::Billable,
                },
                payload: &payload,
            };
            let mapped = map_journal_event(&event, CURRENT_MAPPING_V, &BTreeSet::new())
                .expect("a valid record");
            assert_eq!(mapped.row.is_engagement(), signal);
            // The payload above carries the visitor of the request on purpose.
            if signal {
                assert_no_identity(&mapped.row);
            } else {
                assert_eq!(mapped.row.visitor_id, visitor);
            }
            assert_eq!(
                mapped.target == RawTarget::Production,
                environment == "production",
                "{}: a signal goes where its pageview goes",
                event.event_id
            );
            mapped
        })
        .collect()
}

/// privacy.md: next to `pageview_id` a visitor of the report's own day would
/// tie the visitor-days on both sides of midnight together.
fn assert_no_identity(row: &RawEvent) {
    assert_eq!(row.visitor_id, None, "{}", row.event_id);
    assert_eq!(
        (row.browser.as_str(), row.browser_major),
        ("", 0),
        "{}",
        row.event_id
    );
    assert_eq!((row.os.as_str(), row.os_major), ("", 0), "{}", row.event_id);
    assert_eq!(row.device_type, DeviceType::Unknown, "{}", row.event_id);
}

fn production_days(case: &Value) -> BTreeMap<NaiveDate, Vec<RawEvent>> {
    days_of(case, RawTarget::Production)
}

fn days_of(case: &Value, target: RawTarget) -> BTreeMap<NaiveDate, Vec<RawEvent>> {
    let mut days: BTreeMap<NaiveDate, Vec<RawEvent>> = BTreeMap::new();
    for mapped in mapped(case) {
        if mapped.target == target {
            days.entry(mapped.row.analytic_date)
                .or_default()
                .push(mapped.row);
        }
    }
    days
}

/// One optional `<dimension>:is:<value>` of the request.
struct Is(Option<(String, String)>);

impl Is {
    fn of(query: &Value) -> Self {
        Self(query["filter"][0].as_str().map(|expression| {
            let (dimension, value) = expression.split_once(":is:").expect("an `is` filter");
            (dimension.to_owned(), value.to_owned())
        }))
    }
}

impl PopulationFilter for Is {
    fn positive(&self, event: &DayEvent<'_>) -> bool {
        self.0
            .as_ref()
            .is_none_or(|(dimension, value)| &event.value(dimension) == value)
    }

    fn negative(&self, _: &DayEvent<'_>) -> bool {
        false
    }
}

fn add(total: &mut Engagement, more: Engagement) {
    total.ms += more.ms;
    total.pageviews += more.pageviews;
}

/// `time_on_page` of a period from raw rows, by path or as one row (`""`).
fn from_raw(
    days: &BTreeMap<NaiveDate, Vec<RawEvent>>,
    (from, to): (NaiveDate, NaiveDate),
    before: Option<DateTime<Utc>>,
    filter: &Is,
    by_path: bool,
) -> BTreeMap<String, PopulationCell> {
    let mut rows: BTreeMap<String, PopulationCell> = BTreeMap::new();
    for events in days.range(from..=to).map(|(_, events)| events) {
        let events: Vec<MetricEvent> = events.iter().map(to_metric_event).collect();
        let population = DayPopulation::new(&events, before, filter);
        let rule = if by_path {
            population.rows_by("path")
        } else {
            RowRule::one()
        };
        for (value, cell) in population
            .fold(PopulationWindow::default(), &rule, &[])
            .cells
        {
            let row = rows.entry(value).or_default();
            row.pageviews += cell.pageviews;
            row.events += cell.events;
            row.server_events += cell.server_events;
            add(&mut row.engagement, cell.engagement);
        }
    }
    rows
}

fn total(rows: &BTreeMap<String, PopulationCell>) -> Engagement {
    rows.values().fold(Engagement::default(), |mut sum, row| {
        add(&mut sum, row.engagement);
        sum
    })
}

/// The path cells the builder stores, which is what a report will read.
fn from_aggregates(build: &DayBuild) -> BTreeMap<String, Engagement> {
    let mut rows: BTreeMap<String, Engagement> = BTreeMap::new();
    for row in build.agg_dim.iter().filter(|row| row.dimension == "path") {
        add(
            rows.entry(row.value.clone()).or_default(),
            Engagement {
                ms: row.engaged_ms,
                pageviews: row.engaged_pageviews,
            },
        );
    }
    rows
}

fn assert_metric(what: &str, metric: &Value, prefix: &str, actual: Engagement) {
    let number = |field: &str| metric[format!("{prefix}{field}")].as_f64();
    assert_eq!(
        number("numerator"),
        Some(actual.ms as f64 / 1_000.0),
        "{what}: numerator"
    );
    assert_eq!(
        number("denominator"),
        Some(actual.pageviews as f64),
        "{what}: denominator"
    );
    let value = if prefix.is_empty() {
        &metric["value"]
    } else {
        &metric["previous"]
    };
    assert_eq!(value.as_f64(), actual.mean_seconds(), "{what}: mean");
}

/// Rows in the order of a breakdown: more events first, then the key, `null`
/// last; the rest past `limit` is `other`.
fn assert_by_path(what: &str, expected: &Value, rows: &BTreeMap<String, PopulationCell>) {
    let count = |cell: &PopulationCell| cell.pageviews + cell.events + cell.server_events;
    let mut ranked: Vec<_> = rows.iter().collect();
    ranked.sort_by_key(|(value, cell)| (std::cmp::Reverse(count(cell)), value.is_empty(), *value));
    let limit = expected["limit"].as_u64().expect("limit") as usize;
    let (top, tail) = ranked.split_at(limit.min(ranked.len()));
    let wanted = expected["rows"].as_array().expect("rows");
    assert_eq!(wanted.len(), top.len(), "{what}: rows");
    for (wanted, (value, cell)) in wanted.iter().zip(top) {
        assert_eq!(wanted["value"].as_str().unwrap_or(""), value.as_str());
        assert_metric(
            &format!("{what} {value}"),
            &wanted["metric"],
            "",
            cell.engagement,
        );
    }
    assert_eq!(
        expected["other"].is_null(),
        tail.is_empty(),
        "{what}: other"
    );
    if !tail.is_empty() {
        let other = tail
            .iter()
            .fold(Engagement::default(), |mut sum, (_, cell)| {
                add(&mut sum, cell.engagement);
                sum
            });
        assert_metric(&format!("{what} other"), &expected["other"], "", other);
    }
}

#[test]
fn engagement_cases_give_the_expected_time_on_page() {
    let (mut from_days, mut entries) = (0, 0);
    for (name, case) in cases() {
        let expected = case["expected"]["time_on_page"]
            .as_array()
            .expect("time_on_page");
        for (index, entry) in expected.iter().enumerate() {
            let what = format!("{name}[{index}]");
            let query = &entry["query"];
            let production = query["environment"] == "production";
            let days = days_of(
                &case,
                if production {
                    RawTarget::Production
                } else {
                    RawTarget::Staging
                },
            );
            let period = (day(query, "from"), day(query, "to"));
            let now = entry["now"].as_str().map(|_| instant(entry, "now"));
            let filter = Is::of(query);
            let rows = from_raw(&days, period, now, &filter, true);
            assert_metric(&what, &entry["metric"], "", total(&rows));
            assert_eq!(
                total(&from_raw(&days, period, now, &filter, false)),
                total(&rows),
                "{what}: rows sum to the total"
            );
            if entry["by_path"].is_object() {
                assert_by_path(&what, &entry["by_path"], &rows);
            }
            if entry["comparison"].is_object() {
                let previous = &entry["comparison"];
                let period = (day(previous, "from"), day(previous, "to"));
                let until = previous["until"]
                    .as_str()
                    .map(|_| instant(previous, "until"));
                let rows = from_raw(&days, period, until, &filter, true);
                assert_metric(&what, &entry["metric"], "previous_", total(&rows));
            }
            // A closed production day without a filter is what the aggregates
            // hold; staging days are never built.
            if production && now.is_none() && filter.0.is_none() {
                let mut stored: BTreeMap<String, Engagement> = BTreeMap::new();
                for events in days.range(period.0..=period.1).map(|(_, events)| events) {
                    for (value, cell) in from_aggregates(&build_day(events, SOURCE, Utc::now())) {
                        add(stored.entry(value).or_default(), cell);
                    }
                }
                let raw: BTreeMap<String, Engagement> = rows
                    .iter()
                    .map(|(value, cell)| (value.clone(), cell.engagement))
                    .collect();
                assert_eq!(stored, raw, "{what}: agg_dim_daily equals raw");
                from_days += 1;
            }
            entries += 1;
        }
    }
    assert_eq!((entries, from_days), (22, 17));
}

/// ADR-0011: with signals in raw, everything the builder writes is what it
/// writes without them, the two new columns aside.
#[test]
fn signals_change_nothing_but_the_engagement_columns() {
    let mut days_with_signals = 0;
    for (name, case) in cases() {
        for (date, events) in production_days(&case) {
            let at = Utc::now();
            let ordinary: Vec<RawEvent> = events
                .iter()
                .filter(|event| !event.is_engagement())
                .cloned()
                .collect();
            if ordinary.len() == events.len() || ordinary.is_empty() {
                continue;
            }
            let with = build_day(&events, SOURCE, at);
            let without = build_day(&ordinary, SOURCE, at);
            let agg_dim: Vec<AggDimRow> = with
                .agg_dim
                .iter()
                .cloned()
                .map(|row| AggDimRow {
                    engaged_ms: 0,
                    engaged_pageviews: 0,
                    ..row
                })
                .collect();
            assert_eq!(DayBuild { agg_dim, ..with }, without, "{name} {date}");
            days_with_signals += 1;
        }
    }
    assert_eq!(days_with_signals, 15);
}

fn case(name: &str) -> Value {
    let found = cases().into_iter().find(|(id, _)| id == name);
    found.expect("case").1
}

fn date(text: &str) -> NaiveDate {
    text.parse().expect("date")
}

/// ADR-0011, the across-midnight rule: a report belongs to the day it was
/// accepted in and counts only next to its pageview. It neither changes nor
/// dirties the pageview's day, and its row carries no visitor.
#[test]
fn a_report_after_midnight_leaves_both_days_as_they_are() {
    let days = production_days(&case("04-across-midnight"));
    let (yesterday, today) = (date("2026-11-11"), date("2026-11-12"));
    let late = &days[&today];
    assert_eq!(late.len(), 1);
    let pageview = &days[&yesterday][0];
    assert_eq!(late[0].pageview_id, pageview.event_id);
    assert!(pageview.visitor_id.is_some());
    assert_no_identity(&late[0]);

    let dirty = DirtyDays::of_production(late, (1, 1, 3)).into_rows(Utc::now());
    let dirty: Vec<NaiveDate> = dirty.iter().map(|row| row.analytic_date).collect();
    assert_eq!(dirty, [today], "yesterday is not rebuilt");
    let built = build_day(late, SOURCE, Utc::now());
    assert!(built.agg_dim.is_empty() && built.visits.is_empty() && built.diag.is_empty());
    assert_eq!(
        built.agg_day.map(|day| (day.visitors, day.pageviews)),
        Some((0, 0))
    );
}

/// A report the worker processes after its day was built is an ordinary late
/// row: it dirties the day, and the rebuild counts it.
#[test]
fn a_report_after_the_build_is_counted_by_the_rebuild_of_its_day() {
    let days = production_days(&case("01-max-of-reports"));
    let events = &days[&date("2026-11-11")];
    let (pageview, reports) = events.split_first().expect("pageview first");
    let path = |events: &[RawEvent]| from_aggregates(&build_day(events, SOURCE, Utc::now()));
    let cell = |ms, pageviews| BTreeMap::from([("/".to_owned(), Engagement { ms, pageviews })]);
    assert_eq!(path(std::slice::from_ref(pageview)), cell(0, 0));
    let dirty = DirtyDays::of_production(&reports[..1], (1, 1, 2)).into_rows(Utc::now());
    assert_eq!(dirty.len(), 1);
    assert_eq!(dirty[0].analytic_date, pageview.analytic_date);
    assert_eq!(path(&events[..2]), cell(15_000, 1));
    // Raw rows come in any order: every report ahead of its pageview.
    let reversed: Vec<RawEvent> = events.iter().rev().cloned().collect();
    assert_eq!(path(&reversed), cell(45_000, 1));
}

/// The report of a bot has no bot mark of its own; the pageview decides.
#[test]
fn a_report_on_the_pageview_of_a_bot_is_not_counted() {
    let days = production_days(&case("08-populations-unchanged"));
    let of_bot: Vec<RawEvent> = days[&date("2026-11-11")]
        .iter()
        .filter(|event| event.device_type == DeviceType::Bot)
        .cloned()
        .collect();
    assert_eq!(of_bot.len(), 1, "the pageview, not its report");
    let with_report: Vec<RawEvent> = days[&date("2026-11-11")]
        .iter()
        .filter(|event| {
            event.event_id == of_bot[0].event_id || event.pageview_id == of_bot[0].event_id
        })
        .cloned()
        .collect();
    assert_eq!(with_report.len(), 2);
    let at = Utc::now();
    let built = build_day(&with_report, SOURCE, at);
    assert!(built.agg_dim.is_empty());
    assert_eq!(built, build_day(&of_bot, SOURCE, at), "one bot, not two");
}

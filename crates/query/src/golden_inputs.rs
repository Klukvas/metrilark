//! Fixture `inputs` of golden 3-09 cases as accepted events (3-05 S4/S5).
//!
//! Shared by the funnel and goal harnesses. What ingestion and the worker
//! derive is derived here with the same rules: `accepted_at` = `received_at`,
//! `analytic_date` through `metrilark_ingestion::time`, `t_raw` clamped as in
//! metrics.md, the path from the URL. Analytic dates and day starts follow
//! the project's `timezone_history` when the fixture has one (40, 41). Not produced at this layer: `visitor_id`
//! is a stable number per fixture `visitor` label (the real one is a salted
//! hash; an input without a label — no IP — has none). Diagnostic are only
//! engagement signals (ADR-0011), stored without a visitor. A bot is the fixture's `device_type: "bot"` (golden 38).

use chrono::{DateTime, Duration, NaiveDate, Utc};
use chrono_tz::Tz;
use metrilark_ingestion::time::TimezoneHistory;
use metrilark_metrics::SourceClass;
use serde_json::Value;
use std::collections::BTreeMap;

/// One fixture input after acceptance.
#[derive(Debug, Clone)]
pub(crate) struct InputEvent {
    pub environment: String,
    pub source_class: SourceClass,
    pub event_id: String,
    pub accepted_at: DateTime<Utc>,
    pub occurred_at: DateTime<Utc>,
    pub analytic_date: NaiveDate,
    pub t_raw: DateTime<Utc>,
    pub visitor_id: Option<u64>,
    pub name: String,
    pub path: String,
    pub referrer_host: String,
    pub referrer_source: String,
    pub is_bot: bool,
    /// `event_id` of the pageview an engagement signal reports; else empty.
    pub pageview_id: String,
    pub engaged_ms: u32,
}

/// The referrer of a fixture body as ingestion stores it: host without
/// `www.` (none if inside the project's domains) and its source name.
fn referrer(body: &Value, domains: &[String]) -> (String, String) {
    use metrilark_ingestion::privacy;
    let Some(raw) = body["referrer"].as_str() else {
        return (String::new(), String::new());
    };
    let is_package = raw.starts_with("android-app:");
    let host = privacy::internal_referrer(privacy::referrer(raw).as_deref(), domains);
    let source = privacy::referrer_source(host.as_deref(), is_package);
    (host.unwrap_or_default(), source.unwrap_or_default())
}

pub(crate) fn timestamp(value: &Value, field: &str) -> DateTime<Utc> {
    let text = value[field]
        .as_str()
        .unwrap_or_else(|| panic!("fixture field {field} is not a string: {value}"));
    DateTime::parse_from_rfc3339(text)
        .unwrap_or_else(|e| panic!("fixture field {field}={text}: {e}"))
        .with_timezone(&Utc)
}

/// `https://example.com/pricing?x=1#y` → `/pricing`; no URL → empty path.
pub(crate) fn url_path(url: Option<&str>) -> String {
    let Some(url) = url else {
        return String::new();
    };
    let after_scheme = url.split_once("://").map_or(url, |(_, rest)| rest);
    let path = after_scheme
        .find('/')
        .map_or("/", |slash| &after_scheme[slash..]);
    path.split(['?', '#']).next().unwrap_or("/").to_owned()
}

/// `t_raw` as in metrics.md and `processing::mapping::t_raw`: clamp
/// `occurred_at` to `[max(accepted_at − 15 min, day_start), accepted_at]`.
fn t_raw(
    accepted: DateTime<Utc>,
    occurred: DateTime<Utc>,
    day_start: DateTime<Utc>,
) -> DateTime<Utc> {
    let lower = (accepted - Duration::minutes(15)).max(day_start);
    occurred.max(lower).min(accepted)
}

fn source_class(label: &str) -> SourceClass {
    match label {
        "public_browser" => SourceClass::PublicBrowser,
        "trusted_server" => SourceClass::TrustedServer,
        other => panic!("unknown fixture source_class {other}"),
    }
}

/// The project's timezone history: `project.timezone_history` lists the
/// earlier zones with their exclusive `until`, `project.timezone` is current.
pub(crate) fn project_history(golden: &Value) -> TimezoneHistory {
    let project = &golden["project"];
    let current: Tz = project["timezone"]
        .as_str()
        .expect("project.timezone")
        .parse()
        .expect("project timezone");
    let switches = project["timezone_history"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .map(|row| {
                    let zone: Tz = row["timezone"]
                        .as_str()
                        .expect("history timezone")
                        .parse()
                        .expect("history zone");
                    (zone, timestamp(row, "until"))
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    TimezoneHistory::from_switches(current, switches)
}

/// Every input of the fixture (one event per input) in input order.
pub(crate) fn input_events(golden: &Value, project_tz: Tz) -> Vec<InputEvent> {
    let history = project_history(golden);
    assert_eq!(
        history.zone_at(DateTime::<Utc>::MAX_UTC),
        project_tz,
        "project_tz is the current zone of the history"
    );
    let mut visitor_ids: BTreeMap<String, u64> = BTreeMap::new();
    let domains: Vec<String> = golden["project"]["domains"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| d.as_str().map(str::to_owned))
        .collect();
    golden["inputs"]
        .as_array()
        .expect("fixture inputs")
        .iter()
        .map(|input| {
            let body = &input["body"];
            assert!(body.is_object(), "one event per input expected: {input}");
            let accepted = timestamp(input, "received_at");
            let occurred = timestamp(body, "occurred_at");
            let day = history.analytic_date_at(accepted);
            let day_start = history.day_start(day).expect("day start");
            let pageview_id = body["pageview_id"].as_str().unwrap_or_default().to_owned();
            let label = input["visitor"].as_str().filter(|_| pageview_id.is_empty());
            let visitor_id = label.map(|label| {
                let next = visitor_ids.len() as u64 + 1;
                *visitor_ids.entry(label.to_owned()).or_insert(next)
            });
            let (referrer_host, referrer_source) = referrer(body, &domains);
            InputEvent {
                environment: input["environment"]
                    .as_str()
                    .expect("environment")
                    .to_owned(),
                source_class: source_class(input["source_class"].as_str().expect("source_class")),
                event_id: body["event_id"].as_str().expect("event_id").to_owned(),
                accepted_at: accepted,
                occurred_at: occurred,
                analytic_date: day,
                t_raw: t_raw(accepted, occurred, day_start),
                visitor_id,
                name: body["name"].as_str().expect("name").to_owned(),
                path: url_path(body["url"].as_str()),
                referrer_host,
                referrer_source,
                is_bot: input["device_type"] == "bot",
                pageview_id,
                engaged_ms: body["engaged_ms"]
                    .as_u64()
                    .map_or(0, |ms| u32::try_from(ms).expect("engaged_ms")),
            }
        })
        .collect()
}

#[test]
fn url_path_strips_scheme_host_query_and_fragment() {
    assert_eq!(
        url_path(Some("https://example.com/pricing?a=1#x")),
        "/pricing"
    );
    assert_eq!(url_path(Some("https://example.com")), "/");
    assert_eq!(url_path(None), "");
}

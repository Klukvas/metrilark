//! ADR-0006 «Проверка» п. 12 (3-07 S5): a change of `metrics_v`.
//!
//! Only `metrics_v` 1 exists, so the harness ages the day markers instead:
//! after each compared report of a case with frozen days (`raw_floor_date`),
//! every `agg_day` row is rewritten with `metrics_v` 0, as if built by the
//! previous version, and the same report is asked again. The product must
//! answer what it answered before, with the frozen days of the period that
//! have a marker listed in `legacy_metrics_v_days` (frozen aggregates are
//! read as they are and flagged; days within raw are read from raw). Then
//! the product day builder runs: every day within raw is built again at the
//! current version, and the answer lists only the frozen days still aged.
//! At the end the saved markers are put back, so the case goes on as before.
//!
//! Every report of these cases is filtered. A filtered report reads raw
//! (3-10 S5) and must answer as before and list nothing, except an overview
//! in the project timezone filtered by one exact value: it reads the frozen
//! aggregates (3-10 S9-1, golden 51) and lists the frozen days like its
//! unfiltered twin, which is asked as well.
use super::chain::CaseRun;
use super::report::{Outcome, Verdict, comparable, mismatch, same};
use super::warehouse;
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_processing::CURRENT_METRICS_V;
use metrilark_query::{ReportFilter, timezone_matches_project};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeSet;
use uuid::Uuid;

/// The cases with frozen days whose reports are asked again.
pub const VERSION_CASES: [&str; 2] = [
    "51-daily-tail-raw-retention",
    "53-daily-tail-until-raw-retention",
];
/// The version the aged markers carry.
const PREVIOUS_METRICS_V: u16 = 0;
const MARKER_DAYS: &str = include_str!("sql/marker_days.ch.sql");
const SAVE_CREATE: &str = include_str!("sql/markers_save_create.ch.sql");
const SAVE: &str = include_str!("sql/markers_save.ch.sql");
const CLEAR: &str = include_str!("sql/markers_clear.ch.sql");
const AGED: &str = include_str!("sql/markers_aged.ch.sql");
const RESTORE: &str = include_str!("sql/markers_restore.ch.sql");
const SAVE_DROP: &str = include_str!("sql/markers_save_drop.ch.sql");

#[derive(Debug, Deserialize, clickhouse::Row)]
struct MarkerDay {
    #[serde(with = "clickhouse::serde::uuid")]
    environment_id: Uuid,
    day: String,
    metrics_v: u16,
}

async fn marker_days(project: Uuid) -> Vec<MarkerDay> {
    warehouse::admin()
        .query(MARKER_DAYS)
        .param("project", project)
        .fetch_all()
        .await
        .expect("marker days")
}

async fn execute(query: clickhouse::query::Query, step: &str) {
    query
        .execute()
        .await
        .unwrap_or_else(|error| panic!("metrics_v markers, {step}: {error}"));
}

fn date(value: &Value) -> Option<NaiveDate> {
    value.as_str()?.parse().ok()
}

/// The answer as it must read with `legacy` frozen days: an answer with a
/// period gains (or loses) the list; an error answer stays as it is.
fn with_legacy(answer: &Value, legacy: &[String]) -> Value {
    let mut expected = answer.clone();
    if let Some(object) = expected.as_object_mut()
        && object.contains_key("period")
    {
        object.remove("legacy_metrics_v_days");
        if !legacy.is_empty() {
            object.insert("legacy_metrics_v_days".into(), legacy.into());
        }
    }
    expected
}

/// One request п. 12 asks again, with its answer before the markers aged.
struct Probe {
    label: &'static str,
    request: Value,
    before: Value,
}

/// An overview without a goal, in the project timezone (asked or by
/// default), whose filter the server reads from aggregates: the only
/// filtered report that reads them (3-10 S9-1).
pub(super) fn reads_aggregates_filtered(request: &Value, project_timezone: &str) -> bool {
    let query = &request["query"];
    let filters: Vec<String> = query["filter"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    let exact = !filters.is_empty()
        && ReportFilter::parse(&filters)
            .ok()
            .and_then(|filter| filter.aggregate_form())
            .is_some();
    let in_project_timezone = query["timezone"]
        .as_str()
        .is_none_or(|timezone| timezone_matches_project(timezone, project_timezone));
    request["operation"] == "getOverviewReport"
        && query.get("goal_id").is_none()
        && in_project_timezone
        && exact
}

fn has_filter(request: &Value) -> bool {
    request["query"]["filter"]
        .as_array()
        .is_some_and(|filters| !filters.is_empty())
}

/// The request without its `filter`, if it has one.
fn without_filter(request: &Value) -> Option<Value> {
    if !has_filter(request) {
        return None;
    }
    let mut twin = request.clone();
    twin["query"].as_object_mut()?.remove("filter");
    Some(twin)
}

impl CaseRun<'_> {
    fn version_scope(&self, request: &Value) -> Option<(Uuid, NaiveDate)> {
        if !VERSION_CASES.contains(&self.name.as_str()) {
            return None;
        }
        let floor = date(&self.case["project"]["raw_floor_date"])?;
        let environment = request["query"]["environment"].as_str()?;
        Some((self.tenants[0].environments[environment].0, floor))
    }

    /// Frozen days of the answer's period whose marker has another version
    /// than the current one, for the request's environment.
    async fn legacy_days(
        &self,
        environment: Uuid,
        floor: NaiveDate,
        answer: &Value,
    ) -> Vec<String> {
        let (Some(from), Some(to)) = (
            date(&answer["period"]["from"]),
            date(&answer["period"]["to"]),
        ) else {
            return Vec::new();
        };
        let days: BTreeSet<String> = marker_days(self.tenants[0].project)
            .await
            .into_iter()
            .filter(|marker| marker.environment_id == environment)
            .filter(|marker| marker.metrics_v != CURRENT_METRICS_V)
            .filter(|marker| {
                marker
                    .day
                    .parse::<NaiveDate>()
                    .is_ok_and(|day| day >= from && day <= to && day < floor)
            })
            .map(|marker| marker.day)
            .collect();
        days.into_iter().collect()
    }

    async fn ask_again(&self, request: &Value, expected: &Value, step: &str) -> Option<String> {
        let again = self.api.request(request).await;
        let actual = comparable(again.0, &again.1);
        (!same(expected, &actual)).then(|| format!("{step}:\n{}", mismatch(expected, &actual)))
    }

    /// п. 12 for one compared report whose first answer is `first`.
    ///
    /// A filtered report that reads raw (3-10 S5) must answer as before and
    /// list no frozen days; one that reads aggregates (S9-1) and its
    /// unfiltered twin read the frozen aggregates as they are and must list
    /// them. Both are asked.
    pub(super) async fn metrics_v_change(
        &mut self,
        at: DateTime<Utc>,
        index: usize,
        request: &Value,
        first: &(u16, Value),
    ) -> Option<Outcome> {
        let (environment, floor) = self.version_scope(request)?;
        self.runtime.versions += 1;
        let mut probes = vec![Probe {
            label: "",
            request: request.clone(),
            before: comparable(first.0, &first.1),
        }];
        if let Some(twin) = without_filter(request) {
            let answer = self.api.request(&twin).await;
            probes.push(Probe {
                label: "unfiltered twin, ",
                before: comparable(answer.0, &answer.1),
                request: twin,
            });
        }
        let admin = warehouse::admin();
        execute(admin.query(SAVE_CREATE), "save table").await;
        execute(admin.query(SAVE), "save").await;
        execute(admin.query(CLEAR), "clear").await;
        execute(
            admin.query(AGED).param("metrics_v", PREVIOUS_METRICS_V),
            "age",
        )
        .await;
        let mut failures = Vec::new();
        let mut aged = Vec::new();
        for probe in &probes {
            let legacy = self.probe_legacy(probe, environment, floor).await;
            if !legacy.is_empty() {
                self.runtime.legacy_answers += 1;
            }
            let expected = with_legacy(&probe.before, &legacy);
            let step = format!("{}aged markers", probe.label);
            failures.extend(self.ask_again(&probe.request, &expected, &step).await);
            aged.push(legacy);
        }
        self.build_days(&self.builder(), at).await;
        let unbuilt: Vec<String> = marker_days(self.tenants[0].project)
            .await
            .into_iter()
            .filter(|marker| marker.metrics_v != CURRENT_METRICS_V)
            .filter(|marker| {
                marker
                    .day
                    .parse::<NaiveDate>()
                    .is_ok_and(|day| day >= floor)
            })
            .map(|marker| marker.day)
            .collect();
        if !unbuilt.is_empty() {
            failures.push(format!("days within raw not built again: {unbuilt:?}"));
        }
        let mut still = Vec::new();
        for probe in &probes {
            let legacy = self.probe_legacy(probe, environment, floor).await;
            let expected = with_legacy(&probe.before, &legacy);
            let step = format!("{}after the day builder", probe.label);
            failures.extend(self.ask_again(&probe.request, &expected, &step).await);
            still.push(legacy);
        }
        execute(admin.query(CLEAR), "clear").await;
        execute(admin.query(RESTORE), "restore").await;
        execute(admin.query(SAVE_DROP), "drop the saved table").await;
        let verdict = if failures.is_empty() {
            Verdict::Passed
        } else {
            Verdict::Failed(failures.join("\n"))
        };
        Some(Outcome::new(
            &self.name,
            format!(
                "report#{index} with markers of metrics_v {PREVIOUS_METRICS_V}: legacy days {aged:?}, after the day builder {still:?}"
            ),
            verdict,
        ))
    }

    /// The frozen days `probe` must list: none for a filtered request that
    /// reads raw and never the frozen aggregates.
    async fn probe_legacy(
        &self,
        probe: &Probe,
        environment: Uuid,
        floor: NaiveDate,
    ) -> Vec<String> {
        let project_timezone = self.case["project"]["timezone"]
            .as_str()
            .unwrap_or_default();
        if has_filter(&probe.request)
            && !reads_aggregates_filtered(&probe.request, project_timezone)
        {
            return Vec::new();
        }
        self.legacy_days(environment, floor, &probe.before).await
    }
}

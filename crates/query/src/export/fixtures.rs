//! The export against the contract fixtures (4-06 S10).
//!
//! `csv_cells_match_fixtures`: the Rust cell encoder against `cells.json`,
//! the cases `checks/csv_cells.py` holds the reference encoder to.
//!
//! `export_matches_reports_golden`: two golden cases of 3-07, one without
//! a filter (26, Kyiv, three goals) and one with `path:is:/match` (39).
//! Each report of the job is produced by the library harness the golden
//! tests use (F, then the handler's assembly), anchored to the fixture's
//! own answers where it has the same report; the files are composed from
//! those answers, read back and compared with them value by value, then
//! byte for byte with `fixtures/csv/golden/{no_filter,with_filter}/`,
//! whose structure and `(other)` sums `checks/csv_golden.py` verifies.
//! `METRILARK_BLESS_CSV_GOLDEN=1` rewrites those files from the composer.

use super::csv::{Cell, text_cell};
use super::{
    BREAKDOWN_LIMIT, CsvFile, Dataset, EXPORT_METRICS, ExportJob, ReportAnswers, archive_size,
    compose, write_archive,
};
use crate::breakdown::{assemble_breakdown, fold_breakdown};
use crate::compare::CompareMode;
use crate::dimensions::builtin_dimensions;
use crate::filter::ReportFilter;
use crate::goal_rows::{GoalsPeriodSide, assemble_goals_data, goals_baseline};
use crate::goals::VisitorsSide;
use crate::golden_goals::{
    as_numbers, day_folds, goal_specs, merged_gaps, produce_goals, produce_overview, raw_event,
    reports, validated,
};
use crate::golden_inputs::input_events;
use crate::golden_timeseries::{fixture, normalized, produce};
use crate::overview::{SideTotals, assemble_metrics};
use crate::population::{DayCut, population_day_dim, population_day_side};
use crate::request::ReportRequest;
use crate::routing::{CURRENT_METRICS_V, matching_day_cut};
use chrono_tz::Tz;
use metrilark_metrics::RawEvent;
use serde_json::{Value, json};
use std::path::PathBuf;

const CELLS: &str = include_str!("../../../../docs/contracts/fixtures/csv/cells.json");
const BLESS: &str = "METRILARK_BLESS_CSV_GOLDEN";
const ENVIRONMENT: &str = "production";
const DATASETS: [Dataset; 4] = [
    Dataset::Overview,
    Dataset::TimeseriesDay,
    Dataset::Breakdowns,
    Dataset::Goals,
];

#[test]
fn csv_cells_match_fixtures() {
    let doc: Value = serde_json::from_str(CELLS).expect("cells.json");
    let cases = doc["cases"].as_array().expect("cases");
    for case in cases {
        let id = case["id"].as_str().expect("id");
        let cell = match case["column"].as_str() {
            Some("text") => text_cell(case["input"].as_str().expect("text input")),
            Some("number") => {
                let number = case["input"].as_number().expect("number input").clone();
                Cell::Number(number).encode()
            }
            other => panic!("{id}: column {other:?}"),
        };
        assert_eq!(cell, case["expected"].as_str().expect("expected"), "{id}");
    }
    assert!(cases.len() >= 24, "cells.json lost cases");
}

struct GoldenCase {
    dir: &'static str,
    fixture: &'static str,
    filters: &'static [&'static str],
}

const CASES: [GoldenCase; 2] = [
    GoldenCase {
        dir: "no_filter",
        fixture: include_str!("../../../../docs/contracts/fixtures/golden/26-goal-matching.json"),
        filters: &[],
    },
    GoldenCase {
        dir: "with_filter",
        fixture: include_str!("../../../../docs/contracts/fixtures/golden/39-filter-levels.json"),
        filters: &["path:is:/match"],
    },
];

#[test]
fn export_matches_reports_golden() {
    for case in &CASES {
        let golden: Value = serde_json::from_str(case.fixture).expect("golden");
        let job = Job::new(&golden, case);
        let answers = job.answers();
        job.assert_anchors(&answers);
        let filters: Vec<String> = case.filters.iter().map(|f| (*f).to_owned()).collect();
        let export = ExportJob {
            export_id: "exp_01j3tw4000e0080000000000x1",
            project_id: golden["expected"]["reports"][0]["response"]["scope"]["project_id"]
                .as_str()
                .expect("project TypeID"),
            environment: ENVIRONMENT,
            period: job.req.period,
            timezone: job.req.report_timezone,
            filters: &filters,
            datasets: &DATASETS,
        };
        let files = compose(&export, &answers).expect("compose");
        assert_files_answer(&files, &answers, case.dir);
        let mut zip = Vec::new();
        let at = job.req.now.naive_utc();
        let written = write_archive(&files, at, &mut zip).expect("archive");
        assert_eq!(written, archive_size(&files));
        assert_golden_files(case.dir, &files);
    }
}

/// One export of a golden case: its single day, the clock of the fixture's
/// first report and the events of the environment on that day.
struct Job<'a> {
    golden: &'a Value,
    req: ReportRequest,
    processed_until: Value,
    filter: ReportFilter,
    events: Vec<RawEvent>,
}

impl<'a> Job<'a> {
    fn new(golden: &'a Value, case: &GoldenCase) -> Self {
        let first = &golden["expected"]["reports"][0];
        let req = validated(
            golden,
            &query_report(golden, first, "getOverviewReport", json!({})),
        );
        assert_eq!(req.period.from, req.period.to, "a one-day golden period");
        let tz_name = golden["project"]["timezone"].as_str().expect("timezone");
        let tz: Tz = tz_name.parse().expect("project timezone");
        let events = input_events(golden, tz)
            .iter()
            .filter(|e| e.environment == ENVIRONMENT && e.analytic_date == req.period.from)
            .map(|e| raw_event(e, tz_name))
            .collect();
        let expressions: Vec<String> = case.filters.iter().map(|f| (*f).to_owned()).collect();
        Self {
            golden,
            req,
            processed_until: first["response"]["freshness"]["processed_until"].clone(),
            filter: ReportFilter::parse(&expressions).expect("filter"),
            events,
        }
    }

    /// A request of `operation` for the job's period, as the fixtures write one.
    fn report(&self, operation: &str, extra: Value) -> Value {
        query_report(
            self.golden,
            &self.golden["expected"]["reports"][0],
            operation,
            extra,
        )
    }

    fn with_filters(&self, mut data: Value) -> Value {
        if !self.filter.is_empty() {
            data["filters"] = self.filter.to_json();
        }
        data
    }

    fn day_cut(&self) -> DayCut {
        let day = self.req.period.from;
        DayCut::project_day(matching_day_cut(day, None, self.req.report_tz, self.req.now).cut)
    }

    fn answers(&self) -> ReportAnswers {
        ReportAnswers {
            overview: self.overview(),
            timeseries: EXPORT_METRICS.iter().map(|m| self.series(m)).collect(),
            breakdowns: builtin_dimensions()
                .into_iter()
                .map(|d| {
                    let data = self.breakdown(&d.dimension);
                    (d.dimension, data)
                })
                .collect(),
            goals: Some(self.goals()),
        }
    }

    /// `getOverviewReport`: the envelope parts of the harness, and with a
    /// filter the population fold of the day (golden_filters).
    fn overview(&self) -> Value {
        let folds = day_folds(self.golden, ENVIRONMENT);
        let merged = merged_gaps(self.golden, ENVIRONMENT);
        let report = self.report("getOverviewReport", json!({}));
        let produced = produce_overview(self.golden, &report, None, &folds, &merged);
        let data = if self.filter.is_empty() {
            produced.data
        } else {
            let (totals, _) = self.population(&[]);
            let metrics = assemble_metrics(
                SideTotals {
                    totals,
                    unavailable: false,
                },
                None,
                CompareMode::None,
                false,
                true,
            );
            self.with_filters(json!({ "metrics": metrics }))
        };
        json!({
            "generated_at": self.golden["expected"]["reports"][0]["response"]["generated_at"],
            "freshness": {
                "processed_until": self.processed_until,
                "is_complete": produced.is_complete,
            },
            "metrics_v": CURRENT_METRICS_V,
            "data_gaps": produced.data_gaps,
            "data": data,
        })
    }

    fn population(
        &self,
        goals: &[crate::goals::GoalDimKey],
    ) -> (metrilark_metrics::DayTotals, Vec<crate::goals::GoalDimCell>) {
        population_day_side(
            &self.events,
            self.day_cut(),
            &self.filter,
            goals,
            self.req.period.from,
        )
    }

    fn series(&self, metric: &str) -> Value {
        let report = self.report(
            "getTimeseriesReport",
            json!({ "metric": metric, "interval": "day" }),
        );
        let fixture = fixture(self.golden, ENVIRONMENT).with_filter(self.filter.clone());
        let built = produce(&report, &fixture).built;
        self.with_filters(json!({ "timeseries": built.timeseries }))
    }

    /// `getBreakdownReport` of one day: the report population of the day
    /// by `dimension` (the handler's raw read, filter or not), top 1000.
    fn breakdown(&self, dimension: &str) -> Value {
        let (rows, _) =
            population_day_dim(&self.events, self.day_cut(), &self.filter, dimension, None);
        let fold = fold_breakdown(&[rows], BREAKDOWN_LIMIT as usize, None);
        let breakdown = assemble_breakdown(
            dimension,
            BREAKDOWN_LIMIT,
            &fold,
            None,
            CompareMode::None,
            false,
            true,
            false,
            false,
        );
        self.with_filters(json!({ "breakdown": breakdown }))
    }

    fn goals(&self) -> Value {
        let specs = goal_specs(self.golden);
        if self.filter.is_empty() {
            let folds = day_folds(self.golden, ENVIRONMENT);
            let merged = merged_gaps(self.golden, ENVIRONMENT);
            let report = self.report("getGoalsReport", json!({}));
            return produce_goals(self.golden, &report, &specs, &folds, &merged).data;
        }
        let keys: Vec<_> = specs.iter().map(|spec| spec.key.clone()).collect();
        let (totals, cells) = self.population(&keys);
        let days = [self.req.period.from];
        let data = assemble_goals_data(
            &specs,
            GoalsPeriodSide {
                cells: &cells,
                days: &days,
                unavailable: false,
                visitors: VisitorsSide {
                    visitors: totals.visitors,
                    unavailable: false,
                },
            },
            &goals_baseline(CompareMode::None, None, false, None),
            true,
        );
        self.with_filters(data)
    }

    /// The fixture's own answers to the same request: the overview KPI of
    /// 26 (before the goal's metrics), the goals and the series of 39.
    fn assert_anchors(&self, answers: &ReportAnswers) {
        let mut anchored = 0;
        for fixture in reports(self.golden, "getOverviewReport") {
            if !self.same_request(fixture) {
                continue;
            }
            let kpi: Vec<Value> = fixture["response"]["data"]["metrics"]
                .as_array()
                .expect("metrics")
                .iter()
                .take(EXPORT_METRICS.len())
                .cloned()
                .collect();
            let ours = &answers.overview["data"]["metrics"];
            assert_eq!(as_numbers(ours), as_numbers(&json!(kpi)), "overview KPI");
            anchored += 1;
        }
        for fixture in reports(self.golden, "getGoalsReport") {
            if self.same_request(fixture) {
                let ours = answers.goals.as_ref().expect("goals");
                assert_eq!(
                    as_numbers(ours),
                    as_numbers(&fixture["response"]["data"]),
                    "goals"
                );
                anchored += 1;
            }
        }
        for fixture in reports(self.golden, "getTimeseriesReport") {
            let metric = fixture["request"]["query"]["metric"]
                .as_str()
                .expect("metric");
            let Some(index) = EXPORT_METRICS.iter().position(|m| *m == metric) else {
                continue;
            };
            if self.same_request(fixture) && fixture["request"]["query"]["goal_id"].is_null() {
                let ours = &answers.timeseries[index];
                let theirs = &fixture["response"]["data"];
                assert_eq!(normalized(ours), normalized(theirs), "series {metric}");
                anchored += 1;
            }
        }
        assert!(anchored >= 2, "golden case anchors: {anchored}");
    }

    /// Same environment, period and filters, no comparison.
    fn same_request(&self, fixture: &Value) -> bool {
        let query = &fixture["request"]["query"];
        let filters: Vec<String> = query["filter"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| f.as_str().map(str::to_owned))
            .collect();
        query["environment"] == ENVIRONMENT
            && query["from"] == self.req.period.from.to_string()
            && query["to"] == self.req.period.to.to_string()
            && query["compare"].as_str().unwrap_or("none") == "none"
            && ReportFilter::parse(&filters).ok().as_ref() == Some(&self.filter)
    }
}

fn query_report(golden: &Value, first: &Value, operation: &str, extra: Value) -> Value {
    let base = &first["request"]["query"];
    let mut query = json!({
        "environment": ENVIRONMENT,
        "from": base["from"],
        "to": base["to"],
        "timezone": golden["project"]["timezone"],
        "compare": "none",
    });
    if let Value::Object(extra) = extra {
        for (key, value) in extra {
            query[key] = value;
        }
    }
    json!({
        "request": { "operation": operation, "query": query },
        "response": {
            "generated_at": first["response"]["generated_at"],
            "freshness": first["response"]["freshness"],
        },
    })
}

/// One field read back from a file: quoted text or a bare token.
#[derive(Debug, Clone, PartialEq)]
enum Field {
    Quoted(String),
    Bare(String),
}

/// RFC 4180 records of one file; the BOM and the CRLF framing asserted.
fn records(file: &CsvFile) -> Vec<Vec<Field>> {
    let text = std::str::from_utf8(&file.bytes).expect("utf-8");
    let text = text.strip_prefix('\u{FEFF}').expect("BOM");
    let body = text
        .strip_suffix("\r\n")
        .expect("CRLF after the last record");
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut chars = body.chars().peekable();
    loop {
        if chars.peek() == Some(&'"') {
            chars.next();
            let mut value = String::new();
            while let Some(ch) = chars.next() {
                if ch == '"' {
                    if chars.peek() == Some(&'"') {
                        chars.next();
                        value.push('"');
                        continue;
                    }
                    break;
                }
                value.push(ch);
            }
            row.push(Field::Quoted(value));
        } else {
            let value: String =
                std::iter::from_fn(|| chars.next_if(|c| *c != ',' && *c != '\r')).collect();
            row.push(Field::Bare(value));
        }
        match chars.next() {
            Some(',') => {}
            Some('\r') => {
                assert_eq!(chars.next(), Some('\n'), "{}: CRLF", file.name);
                rows.push(std::mem::take(&mut row));
            }
            None => {
                rows.push(row);
                return rows;
            }
            Some(other) => panic!("{}: {other:?} after a field", file.name),
        }
    }
}

/// A JSON value as its file field reads: null, a number or a boolean; a
/// date or an instant stays its text.
fn json_of(field: &Field) -> Value {
    match field {
        Field::Bare(text) if text.is_empty() => Value::Null,
        Field::Bare(text) => serde_json::from_str(text).unwrap_or_else(|_| json!(text)),
        Field::Quoted(text) => json!(text),
    }
}

/// Every record of the data files against the answer it came from: the
/// metric, its value, numerator, denominator and reason, and the leading
/// cells (date, dimension value, goal).
fn assert_files_answer(files: &[CsvFile], answers: &ReportAnswers, dir: &str) {
    let by_name = |name: &str| {
        files
            .iter()
            .find(|f| f.name == name)
            .unwrap_or_else(|| panic!("{dir}: {name}"))
    };
    let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(
        &names[..4],
        [
            "meta.csv",
            "data_gaps.csv",
            "overview.csv",
            "timeseries_day.csv"
        ]
    );
    assert_eq!(names.last(), Some(&"goals.csv"));
    let overview: Vec<(Vec<Value>, Value)> = answers.overview["data"]["metrics"]
        .as_array()
        .expect("metrics")
        .iter()
        .map(|m| (vec![], m.clone()))
        .collect();
    assert_metric_records(by_name("overview.csv"), 0, &overview);
    let mut series = Vec::new();
    for data in &answers.timeseries {
        let result = &data["timeseries"];
        for point in result["points"].as_array().expect("points") {
            let mut metric = point.clone();
            metric["key"] = result["metric"].clone();
            series.push((vec![point["incomplete"].clone()], metric));
        }
    }
    series.sort_by_key(|(_, m)| {
        let start = m["start"].as_str().unwrap_or_default().to_owned();
        let order = EXPORT_METRICS.iter().position(|k| m["key"] == *k);
        (start, order)
    });
    assert_metric_records(by_name("timeseries_day.csv"), 1, &series);
    for (dimension, data) in &answers.breakdowns {
        let result = &data["breakdown"];
        let mut expected = Vec::new();
        for row in result["rows"].as_array().expect("rows") {
            for metric in row["metrics"].as_array().expect("metrics") {
                expected.push((vec![row["value"].clone(), json!(false)], metric.clone()));
            }
        }
        for metric in result["other"]["metrics"].as_array().into_iter().flatten() {
            expected.push((vec![Value::Null, json!(true)], metric.clone()));
        }
        let name = super::breakdown_file_name(dimension);
        assert_metric_records(by_name(&name), 0, &expected);
    }
    let goals = answers.goals.as_ref().expect("goals");
    let mut expected = Vec::new();
    for row in goals["goals"]["rows"].as_array().expect("goal rows") {
        for metric in row["metrics"].as_array().expect("metrics") {
            let lead = vec![
                row["goal_id"].clone(),
                row["name"].clone(),
                row["source_class"].clone(),
            ];
            expected.push((lead, metric.clone()));
        }
    }
    assert_metric_records(by_name("goals.csv"), 0, &expected);
}

/// `skip` leading fields are checked elsewhere (the date of a point).
fn assert_metric_records(file: &CsvFile, skip: usize, expected: &[(Vec<Value>, Value)]) {
    let records = records(file);
    assert_eq!(records.len() - 1, expected.len(), "{}: records", file.name);
    for (record, (lead, metric)) in records[1..].iter().zip(expected) {
        let fields: Vec<Value> = record.iter().map(json_of).collect();
        let at = skip + lead.len();
        let lead_read = &fields[skip..at];
        let lead_want: Vec<Value> = lead
            .iter()
            .map(|v| {
                if v.is_boolean() {
                    json!(v.to_string())
                } else {
                    v.clone()
                }
            })
            .collect();
        let lead_read: Vec<Value> = lead_read
            .iter()
            .zip(&record[skip..at])
            .map(|(value, field)| match field {
                Field::Bare(text) if text == "true" || text == "false" => json!(text),
                _ => value.clone(),
            })
            .collect();
        assert_eq!(lead_read, lead_want, "{}: lead cells", file.name);
        let field = |offset: usize| fields[at + offset].clone();
        let want = |key: &str| metric.get(key).cloned().unwrap_or(Value::Null);
        assert_eq!(field(0), metric["key"], "{}", file.name);
        for (offset, key) in [(2, "value"), (3, "numerator"), (4, "denominator")] {
            assert_eq!(
                as_numbers(&field(offset)),
                as_numbers(&want(key)),
                "{}: {key} of {metric}",
                file.name
            );
        }
        assert_eq!(
            field(6),
            want("reason"),
            "{}: reason of {metric}",
            file.name
        );
    }
}

fn golden_dir(dir: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/contracts/fixtures/csv/golden")
        .join(dir)
}

fn assert_golden_files(dir: &str, files: &[CsvFile]) {
    let root = golden_dir(dir);
    if std::env::var_os(BLESS).is_some() {
        bless(&root, files);
    }
    let mut stored: Vec<String> = std::fs::read_dir(&root)
        .unwrap_or_else(|error| panic!("{}: {error}", root.display()))
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    stored.sort();
    let mut produced: Vec<String> = files.iter().map(|f| f.name.clone()).collect();
    produced.sort();
    assert_eq!(stored, produced, "{dir}: the golden file set");
    for file in files {
        let want = std::fs::read(root.join(&file.name)).expect("golden file");
        assert!(
            want == file.bytes,
            "{dir}/{}: differs from the golden file",
            file.name
        );
    }
}

fn bless(root: &std::path::Path, files: &[CsvFile]) {
    if root.exists() {
        std::fs::remove_dir_all(root).expect("clear the golden dir");
    }
    std::fs::create_dir_all(root).expect("golden dir");
    for file in files {
        std::fs::write(root.join(&file.name), &file.bytes).expect("write golden file");
    }
}

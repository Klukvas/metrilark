//! The files of an export from the answers of the report operations
//! (docs/contracts/README.md «Состав архива экспорта», decision D-14): the
//! caller runs the same `crates/query` assembly that answers
//! `getOverviewReport`, `getTimeseriesReport`, `getBreakdownReport` and
//! `getGoalsReport` with the job's parameters, and this module only lays
//! those answers out, so a file's numbers are the operation's numbers.

use super::archive::file_name_ok;
use super::csv::{Cell, CsvBuilder, CsvFile};
use super::metric::{METRIC_COLUMNS, metric_cells};
use crate::dimensions::builtin_dimensions;
use crate::period::Period;
use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use serde_json::Value;
use std::collections::BTreeMap;

/// The metrics of `overview.csv` and of `timeseries_day.csv`, in the
/// dictionary order of the README.
pub const EXPORT_METRICS: [&str; 8] = [
    "visitors",
    "visits",
    "pageviews",
    "events",
    "server_events",
    "views_per_visit",
    "bounce_rate",
    "visit_duration",
];

/// `getBreakdownReport` `limit` of an export: the top 1000 and `(other)`.
pub const BREAKDOWN_LIMIT: u32 = 1000;

/// `ExportRequest.datasets`, in the contract's order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Dataset {
    Overview,
    TimeseriesDay,
    Breakdowns,
    Goals,
}

impl Dataset {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "overview" => Some(Self::Overview),
            "timeseries_day" => Some(Self::TimeseriesDay),
            "breakdowns" => Some(Self::Breakdowns),
            "goals" => Some(Self::Goals),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Overview => "overview",
            Self::TimeseriesDay => "timeseries_day",
            Self::Breakdowns => "breakdowns",
            Self::Goals => "goals",
        }
    }
}

/// The job as `export.request` stores it, plus its ids.
#[derive(Debug, Clone, Copy)]
pub struct ExportJob<'a> {
    /// TypeID `exp_…`.
    pub export_id: &'a str,
    /// TypeID `prj_…`.
    pub project_id: &'a str,
    pub environment: &'a str,
    pub period: Period,
    /// The canonical zone name the reports were asked in.
    pub timezone: &'a str,
    pub filters: &'a [String],
    /// Contract order, no repeats.
    pub datasets: &'a [Dataset],
}

/// The answers of one job, each the `data` object of its operation except
/// the overview, whose whole envelope `meta.csv` and `data_gaps.csv` read.
#[derive(Debug, Clone, Default)]
pub struct ReportAnswers {
    /// `getOverviewReport`, asked first and always.
    pub overview: Value,
    /// `getTimeseriesReport` `data`, `interval=day`, one per [`EXPORT_METRICS`].
    pub timeseries: Vec<Value>,
    /// `getBreakdownReport` `data` with `limit` [`BREAKDOWN_LIMIT`]: every
    /// built-in dimension in the order of [`builtin_dimensions`], then the
    /// `prop:{key}` ones by key.
    pub breakdowns: Vec<(String, Value)>,
    /// `getGoalsReport` `data`.
    pub goals: Option<Value>,
}

/// An answer that does not have the shape of its operation: a bug of the
/// caller, never a reason to write a partial file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposeError(pub String);

impl std::fmt::Display for ComposeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "export compose: {}", self.0)
    }
}

impl std::error::Error for ComposeError {}

pub(super) fn shape(what: impl Into<String>) -> ComposeError {
    ComposeError(what.into())
}

/// Every file of the archive, in its order.
pub fn compose(job: &ExportJob<'_>, answers: &ReportAnswers) -> Result<Vec<CsvFile>, ComposeError> {
    let zone: Tz = job
        .timezone
        .parse()
        .map_err(|_| shape(format!("timezone {}", job.timezone)))?;
    let mut files = vec![meta(job, &answers.overview)?, data_gaps(&answers.overview)?];
    for dataset in job.datasets {
        match dataset {
            Dataset::Overview => files.push(overview(&answers.overview["data"])?),
            Dataset::TimeseriesDay => files.push(timeseries_day(&answers.timeseries, zone)?),
            Dataset::Breakdowns => files.extend(breakdowns(&answers.breakdowns)?),
            Dataset::Goals => {
                let goals = answers
                    .goals
                    .as_ref()
                    .ok_or_else(|| shape("goals answer"))?;
                files.push(goals_file(goals)?);
            }
        }
    }
    Ok(files)
}

fn meta(job: &ExportJob<'_>, envelope: &Value) -> Result<CsvFile, ComposeError> {
    let mut file = CsvBuilder::new("meta.csv", &["key", "value"]);
    let mut pair = |key: &str, value: Cell| file.record(&[Cell::text(key), value]);
    pair("export_id", Cell::text(job.export_id));
    pair("project_id", Cell::text(job.project_id));
    pair("environment", Cell::text(job.environment));
    pair("from", Cell::text(job.period.from.to_string()));
    pair("to", Cell::text(job.period.to.to_string()));
    pair("timezone", Cell::text(job.timezone));
    for filter in job.filters {
        pair("filter", Cell::text(filter.as_str()));
    }
    for dataset in job.datasets {
        pair("dataset", Cell::text(dataset.as_str()));
    }
    let generated_at = instant(&envelope["generated_at"], "generated_at")?;
    pair(
        "generated_at",
        Cell::text(super::csv::instant_text(generated_at)),
    );
    let freshness = &envelope["freshness"];
    let processed_until = match &freshness["processed_until"] {
        Value::Null => Cell::Null,
        at => Cell::text(super::csv::instant_text(instant(at, "processed_until")?)),
    };
    pair("processed_until", processed_until);
    let complete = freshness["is_complete"]
        .as_bool()
        .ok_or_else(|| shape("freshness.is_complete"))?;
    pair("is_complete", Cell::text(complete.to_string()));
    let metrics_v = envelope["metrics_v"]
        .as_u64()
        .ok_or_else(|| shape("metrics_v"))?;
    pair("metrics_v", Cell::text(metrics_v.to_string()));
    Ok(file.finish())
}

fn data_gaps(envelope: &Value) -> Result<CsvFile, ComposeError> {
    let gaps = envelope["data_gaps"]
        .as_array()
        .ok_or_else(|| shape("data_gaps"))?;
    let mut rows = gaps
        .iter()
        .map(|gap| {
            let reason = gap["reason"].as_str().ok_or_else(|| shape("gap reason"))?;
            Ok((
                instant(&gap["from"], "gap from")?,
                instant(&gap["to"], "gap to")?,
                reason,
            ))
        })
        .collect::<Result<Vec<_>, ComposeError>>()?;
    rows.sort();
    let mut file = CsvBuilder::new("data_gaps.csv", &["from", "to", "reason"]);
    for (from, to, reason) in rows {
        file.record(&[Cell::Instant(from), Cell::Instant(to), Cell::text(reason)]);
    }
    Ok(file.finish())
}

fn overview(data: &Value) -> Result<CsvFile, ComposeError> {
    let metrics = data["metrics"]
        .as_array()
        .ok_or_else(|| shape("overview metrics"))?;
    let keys: Vec<&str> = metrics.iter().filter_map(|m| m["key"].as_str()).collect();
    if keys != EXPORT_METRICS {
        return Err(shape(format!("overview metrics {keys:?}")));
    }
    let mut file = CsvBuilder::new("overview.csv", &METRIC_COLUMNS);
    for metric in metrics {
        file.record(&metric_cells(metric, None, None)?);
    }
    Ok(file.finish())
}

fn timeseries_day(series: &[Value], zone: Tz) -> Result<CsvFile, ComposeError> {
    if series.len() != EXPORT_METRICS.len() {
        return Err(shape(format!("{} series, not 8", series.len())));
    }
    let mut by_date: BTreeMap<NaiveDate, Vec<Vec<Cell>>> = BTreeMap::new();
    for (data, key) in series.iter().zip(EXPORT_METRICS) {
        let result = &data["timeseries"];
        if result["metric"] != key || result["interval"] != "day" {
            return Err(shape(format!("series of {key}")));
        }
        let points = result["points"].as_array().ok_or_else(|| shape("points"))?;
        for point in points {
            let date = instant(&point["start"], "point start")?
                .with_timezone(&zone)
                .date_naive();
            let incomplete = point["incomplete"]
                .as_bool()
                .ok_or_else(|| shape("point incomplete"))?;
            let mut row = vec![Cell::Date(date), Cell::Bool(incomplete)];
            row.extend(metric_cells(point, Some(result), Some(key))?);
            by_date.entry(date).or_default().push(row);
        }
    }
    let mut header = vec!["date", "incomplete"];
    header.extend(METRIC_COLUMNS);
    let mut file = CsvBuilder::new("timeseries_day.csv", &header);
    for row in by_date.values().flatten() {
        file.record(row);
    }
    Ok(file.finish())
}

/// `breakdown_{dimension}.csv` and `breakdown_prop_{key}.csv`.
pub fn breakdown_file_name(dimension: &str) -> String {
    match dimension.strip_prefix("prop:") {
        Some(key) => format!("breakdown_prop_{key}.csv"),
        None => format!("breakdown_{dimension}.csv"),
    }
}

fn breakdowns(answers: &[(String, Value)]) -> Result<Vec<CsvFile>, ComposeError> {
    check_breakdown_order(answers)?;
    answers
        .iter()
        .map(|(dimension, data)| breakdown(dimension, data))
        .collect()
}

/// All 14 built-ins in their order, then property keys strictly by key.
fn check_breakdown_order(answers: &[(String, Value)]) -> Result<(), ComposeError> {
    let builtins: Vec<String> = builtin_dimensions()
        .into_iter()
        .map(|d| d.dimension)
        .collect();
    let names: Vec<&str> = answers.iter().map(|(d, _)| d.as_str()).collect();
    let (head, props) = names.split_at(builtins.len().min(names.len()));
    let props_sorted = props.windows(2).all(|pair| pair[0] < pair[1]);
    if head != builtins.as_slice() || !props.iter().all(|d| d.starts_with("prop:")) || !props_sorted
    {
        return Err(shape(format!("breakdown order {names:?}")));
    }
    Ok(())
}

fn breakdown(dimension: &str, data: &Value) -> Result<CsvFile, ComposeError> {
    let result = &data["breakdown"];
    if result["dimension"] != dimension || result["limit"] != BREAKDOWN_LIMIT {
        return Err(shape(format!("breakdown of {dimension}")));
    }
    let name = breakdown_file_name(dimension);
    if !file_name_ok(&name) {
        return Err(shape(format!("file name {name}")));
    }
    let mut header = vec!["dimension_value", "is_other"];
    header.extend(METRIC_COLUMNS);
    let mut file = CsvBuilder::new(name, &header);
    let rows = result["rows"]
        .as_array()
        .ok_or_else(|| shape("breakdown rows"))?;
    for row in rows {
        let value = match &row["value"] {
            Value::Null => Cell::Null,
            Value::String(text) => Cell::text(text.as_str()),
            _ => return Err(shape("breakdown row value")),
        };
        record_metrics(&mut file, &[value, Cell::Bool(false)], &row["metrics"])?;
    }
    if !result["other"].is_null() {
        record_metrics(
            &mut file,
            &[Cell::Null, Cell::Bool(true)],
            &result["other"]["metrics"],
        )?;
    }
    Ok(file.finish())
}

fn goals_file(data: &Value) -> Result<CsvFile, ComposeError> {
    let rows = data["goals"]["rows"]
        .as_array()
        .ok_or_else(|| shape("goal rows"))?;
    let mut header = vec!["goal_id", "goal_name", "source_class"];
    header.extend(METRIC_COLUMNS);
    let mut file = CsvBuilder::new("goals.csv", &header);
    for row in rows {
        let text = |field: &str| {
            row[field]
                .as_str()
                .map(Cell::text)
                .ok_or_else(|| shape(format!("goal {field}")))
        };
        let lead = [text("goal_id")?, text("name")?, text("source_class")?];
        record_metrics(&mut file, &lead, &row["metrics"])?;
    }
    Ok(file.finish())
}

/// One record per metric of `metrics`, each after the same leading cells.
fn record_metrics(
    file: &mut CsvBuilder,
    lead: &[Cell],
    metrics: &Value,
) -> Result<(), ComposeError> {
    let metrics = metrics.as_array().ok_or_else(|| shape("metrics"))?;
    for metric in metrics {
        let mut row = lead.to_vec();
        row.extend(metric_cells(metric, None, None)?);
        file.record(&row);
    }
    Ok(())
}

fn instant(value: &Value, what: &str) -> Result<DateTime<Utc>, ComposeError> {
    value
        .as_str()
        .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
        .map(|at| at.with_timezone(&Utc))
        .ok_or_else(|| shape(what.to_owned()))
}

//! A golden case of `docs/contracts/fixtures/golden` and its timeline.
//!
//! The order of the timeline is the procedure of fixtures/README.md («Часы и
//! момент отчёта», 0-33): inputs by `received_at`, reports by their moment M
//! (`now`, else [`MOMENT_WITHOUT_NOW`]); at an equal instant a timezone switch
//! comes first, then inputs, then reports in fixture order. Clocks never go
//! back inside a case.
use chrono::{DateTime, Datelike, Utc};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// M of a report without `now` (fixtures/README.md, «Часы и момент отчёта»).
pub const MOMENT_WITHOUT_NOW: &str = "2026-12-02T00:00:31Z";

/// Every golden file, sorted by name; `12-replay` carries no inputs of its own.
pub fn golden_files() -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/contracts/fixtures/golden");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|error| panic!("golden directory {}: {error}", dir.display()))
        .map(|entry| entry.expect("golden entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    files.sort();
    files
}

/// The file stem, e.g. `01-basic-counters`.
pub fn case_name(path: &Path) -> String {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .expect("golden file name")
        .to_owned()
}

pub fn load(path: &Path) -> Value {
    let bytes = std::fs::read(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    serde_json::from_slice(&bytes).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

pub fn instant(value: &Value, what: &str) -> DateTime<Utc> {
    value
        .as_str()
        .unwrap_or_else(|| panic!("{what}: not a string"))
        .parse()
        .unwrap_or_else(|error| panic!("{what}: {error}"))
}

/// One step of a case, with the instant its clocks are set to. `part` 0 is
/// the top-level project, `part` i the `additional_projects[i - 1]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// `project.timezone_history[history]` ends: the configuration switches.
    TimezoneSwitch { part: usize, history: usize },
    /// `inputs[input]` is sent with the primary clock at `received_at`.
    Input { part: usize, input: usize },
    /// `expected.reports[report]` (top level only) is requested at its moment M.
    Report { report: usize },
}

impl Step {
    fn rank(&self) -> u8 {
        match self {
            Self::TimezoneSwitch { .. } => 0,
            Self::Input { .. } => 1,
            Self::Report { .. } => 2,
        }
    }
}

/// The moment M of `expected.reports[i]`.
pub fn report_moment(report: &Value) -> DateTime<Utc> {
    match report["request"].get("now") {
        Some(now) if !now.is_null() => instant(now, "request.now"),
        _ => MOMENT_WITHOUT_NOW.parse().expect("M constant"),
    }
}

/// The top-level project and every `additional_projects[]` entry (README:
/// one organization, one merged timeline, reports on the top level only).
pub fn parts(case: &Value) -> Vec<&Value> {
    let mut parts = vec![case];
    parts.extend(case["additional_projects"].as_array().into_iter().flatten());
    parts
}

/// The ordered steps of one case.
pub fn timeline(case: &Value) -> Vec<(DateTime<Utc>, Step)> {
    let mut steps: Vec<(DateTime<Utc>, Step, usize, usize)> = Vec::new();
    for (part, project) in parts(case).into_iter().enumerate() {
        let history = project["project"]["timezone_history"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        for (index, entry) in history.iter().enumerate() {
            let at = instant(&entry["until"], "timezone_history.until");
            steps.push((
                at,
                Step::TimezoneSwitch {
                    part,
                    history: index,
                },
                part,
                index,
            ));
        }
        for (index, input) in project["inputs"]
            .as_array()
            .expect("inputs")
            .iter()
            .enumerate()
        {
            let at = instant(&input["received_at"], "received_at");
            steps.push((at, Step::Input { part, input: index }, part, index));
        }
    }
    for (index, report) in case["expected"]["reports"]
        .as_array()
        .expect("expected.reports")
        .iter()
        .enumerate()
    {
        steps.push((
            report_moment(report),
            Step::Report { report: index },
            0,
            index,
        ));
    }
    steps.sort_by_key(|(at, step, part, index)| (*at, step.rank(), *part, *index));
    steps
        .into_iter()
        .map(|(at, step, _, _)| (at, step))
        .collect()
}

/// Whether the input at `index` of `timeline` is the last input of its UTC
/// month (inputs of every part together).
pub fn closes_month(timeline: &[(DateTime<Utc>, Step)], index: usize) -> bool {
    let month = |at: &DateTime<Utc>| (at.year(), at.month());
    let at = &timeline[index].0;
    timeline[index + 1..]
        .iter()
        .find(|(_, step)| matches!(step, Step::Input { .. }))
        .is_none_or(|(next, _)| month(next) != month(at))
}

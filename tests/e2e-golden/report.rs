//! Comparisons of whole expected objects and the run summary.
//!
//! Reports: the whole response against `expected.reports[].response`, minus
//! `generated_at` (README: not compared), status included. An `Error` body
//! (status ≥ 400) is compared without `message` and `request_id`, free text
//! and a per-request id (README «reports[]», as for the ingest `Error`). Ingest: the whole
//! projected answer of every input. Raw: `flags`, UA classification and
//! visitor aliases of accepted events (README «inputs[]»).
use super::case;
use super::warehouse::{DayStage, RawRow};
use chrono::{Days, NaiveDate};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Passed,
    Failed(String),
    /// Needs a runtime that does not exist yet: (reason, owner ticket).
    NotTested(&'static str, &'static str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub case: String,
    pub what: String,
    pub verdict: Verdict,
}

impl Outcome {
    pub fn new(case: &str, what: String, verdict: Verdict) -> Self {
        Self {
            case: case.to_owned(),
            what,
            verdict,
        }
    }
}

fn without_generated_at(mut body: Value) -> Value {
    if let Some(object) = body.as_object_mut() {
        object.remove("generated_at");
    }
    body
}

fn without_error_text(mut body: Value) -> Value {
    if let Some(object) = body.as_object_mut() {
        object.remove("message");
        object.remove("request_id");
    }
    body
}

/// An answer as the golden comparison sees it: an `Error` body without
/// its free text and request id, any other body without `generated_at`.
pub fn comparable(status: u16, body: &Value) -> Value {
    if status >= 400 {
        without_error_text(body.clone())
    } else {
        without_generated_at(body.clone())
    }
}

fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).expect("JSON")
}

pub fn mismatch(expected: &Value, actual: &Value) -> String {
    format!(
        "expected:\n{}\nactual:\n{}",
        pretty(expected),
        pretty(actual)
    )
}

/// JSON equality of values as the contract types them: numbers by value
/// (`3` and `3.0` are one JSON number). Strings, `format: date-time` ones
/// included, byte for byte: an answer writes its instants in UTC with `Z`
/// and fractional seconds only when there are any (3-10 S10b), as the
/// goldens do. Every other difference counts, including a missing or extra
/// member.
pub fn same(expected: &Value, actual: &Value) -> bool {
    match (expected, actual) {
        (Value::Number(a), Value::Number(b)) => a == b || a.as_f64() == b.as_f64(),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(key, a)| b.get(key).is_some_and(|b| same(a, b)))
        }
        (a, b) => a == b,
    }
}

pub fn compare(case: &str, index: usize, report: &Value, (status, body): (u16, Value)) -> Outcome {
    let expected_status = report["status"].as_u64().unwrap_or(200);
    let (expected, actual) = if expected_status >= 400 {
        (
            without_error_text(report["response"].clone()),
            without_error_text(body),
        )
    } else {
        (
            without_generated_at(report["response"].clone()),
            without_generated_at(body),
        )
    };
    let verdict = if u64::from(status) != expected_status {
        Verdict::Failed(format!(
            "status {status}, expected {expected_status}\n{}",
            mismatch(&expected, &actual)
        ))
    } else if !same(&expected, &actual) {
        Verdict::Failed(mismatch(&expected, &actual))
    } else {
        Verdict::Passed
    };
    Outcome::new(case, format!("report#{index}"), verdict)
}

pub fn compare_ingest(case: &str, part: usize, expected: &[Value], actual: &[Value]) -> Outcome {
    let failures: Vec<String> = expected
        .iter()
        .zip(actual)
        .filter(|(expected, actual)| !same(expected, actual))
        .map(|(expected, actual)| {
            format!("seq {}: {}", expected["seq"], mismatch(expected, actual))
        })
        .collect();
    let verdict = if expected.len() != actual.len() {
        Verdict::Failed(format!(
            "{} answers for {} expected",
            actual.len(),
            expected.len()
        ))
    } else if failures.is_empty() {
        Verdict::Passed
    } else {
        Verdict::Failed(failures.join("\n"))
    };
    Outcome::new(case, format!("ingest[{part}]"), verdict)
}

/// The accepted events of one input with their position in the body.
fn accepted(answer: &Value) -> Vec<(usize, String)> {
    answer["results"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|result| result["status"] == "accepted")
        .map(|result| {
            (
                usize::try_from(result["index"].as_u64().expect("index")).expect("index"),
                result["event_id"].as_str().expect("event_id").to_owned(),
            )
        })
        .collect()
}

/// The accepted identity of a raw row (ADR-0002): one `event_id` is accepted
/// once per environment and source class, and again only after its window.
pub type Identity = (Uuid, String, String, i64);

/// The accepted identities of one part as ingestion answered them, built
/// from the inputs and answers alone: what raw must hold, independent of raw.
pub fn accepted_identities(
    project: &Value,
    environments: &BTreeMap<String, Uuid>,
    answers: &[Value],
) -> BTreeSet<Identity> {
    // A missing answer is `ingest[part]`'s failure; its events count as
    // not accepted here, so their raw rows show up as extra.
    project["inputs"]
        .as_array()
        .expect("inputs")
        .iter()
        .zip(answers)
        .flat_map(|(input, answer)| {
            let name = input["environment"].as_str().expect("environment");
            let environment = *environments
                .get(name)
                .unwrap_or_else(|| panic!("seq {}: unknown environment {name}", input["seq"]));
            let source_class = input["source_class"].as_str().expect("source_class");
            let accepted_at =
                case::instant(&input["received_at"], "received_at").timestamp_micros();
            accepted(answer).into_iter().map(move |(_, event_id)| {
                (environment, source_class.to_owned(), event_id, accepted_at)
            })
        })
        .collect()
}

fn identity(row: &RawRow) -> Identity {
    (
        row.environment_id,
        row.source_class.clone(),
        row.event_id.clone(),
        row.accepted_micros,
    )
}

/// Raw rows of one fixture project and what was matched so far.
struct RawIndex<'a> {
    rows: BTreeMap<Identity, &'a RawRow>,
    environments: &'a BTreeMap<String, Uuid>,
    visitors: Vec<(String, Option<String>, String)>,
    failures: Vec<String>,
}

impl RawIndex<'_> {
    /// The accepted events of one input against their rows; returns how many
    /// rows they matched. `accepted_at = received_at` (README `inputs[]`).
    fn check_input(&mut self, input: &Value, answer: &Value) -> usize {
        let seq = &input["seq"];
        let environment = input["environment"].as_str().expect("environment");
        let environment = *self
            .environments
            .get(environment)
            .unwrap_or_else(|| panic!("seq {seq}: unknown environment {environment}"));
        let source_class = input["source_class"].as_str().expect("source_class");
        let accepted_at = case::instant(&input["received_at"], "received_at").timestamp_micros();
        let mut matched = 0;
        for (index, event_id) in accepted(answer) {
            let key = (
                environment,
                source_class.to_owned(),
                event_id.clone(),
                accepted_at,
            );
            let Some(row) = self.rows.get(&key).copied() else {
                self.failures
                    .push(format!("seq {seq}: accepted {event_id} has no raw row"));
                continue;
            };
            matched += 1;
            self.check_row(input, index, row);
        }
        matched
    }

    fn check_row(&mut self, input: &Value, index: usize, row: &RawRow) {
        let at = format!("seq {} {}", input["seq"], row.event_id);
        if let Some(flags) = input["flags"].as_array().and_then(|flags| flags.get(index)) {
            let has = |flag: &str| flags.as_array().expect("flags").iter().any(|f| f == flag);
            if (row.late, row.clock_skew) != (has("late"), has("clock_skew")) {
                self.failures.push(format!(
                    "{at}: late={} clock_skew={}, expected flags {flags}",
                    row.late, row.clock_skew
                ));
            }
        }
        for (field, actual) in [
            ("browser", &row.browser),
            ("os", &row.os),
            ("device_type", &row.device_type),
        ] {
            if let Some(expected) = input[field].as_str()
                && expected != actual
            {
                self.failures
                    .push(format!("{at}: {field}={actual}, expected {expected}"));
            }
        }
        if input["source_class"] != "public_browser" {
            return;
        }
        if input["client"]["ip"].is_string() != row.visitor_id.is_some() {
            self.failures.push(format!(
                "{at}: visitor_id {:?} with client ip {}",
                row.visitor_id, input["client"]["ip"]
            ));
        }
        if let Some(alias) = input["visitor"].as_str() {
            // The salt is the same for every day (README), so the visitor of
            // an alias is the visitor-day: environment, date and id.
            let identity = row
                .visitor_id
                .map(|id| format!("{} {} {id}", row.environment_id, row.analytic_date));
            self.visitors.push((alias.to_owned(), identity, at));
        }
    }
}

/// Same alias ⇔ same `visitor_id` (README `inputs[].visitor`).
fn check_aliases(visitors: &[(String, Option<String>, String)], failures: &mut Vec<String>) {
    for (i, (alias_a, id_a, at_a)) in visitors.iter().enumerate() {
        for (alias_b, id_b, at_b) in &visitors[i + 1..] {
            if (alias_a == alias_b) != (id_a == id_b) {
                failures.push(format!(
                    "visitor alias {alias_a} ({at_a}, {id_a:?}) vs {alias_b} ({at_b}, {id_b:?})"
                ));
            }
        }
    }
}

/// Every accepted event has exactly its row, and no row is left over.
pub fn compare_raw(
    case: &str,
    part: usize,
    project: &Value,
    environments: &BTreeMap<String, Uuid>,
    answers: &[Value],
    rows: &[RawRow],
) -> Outcome {
    let mut index = RawIndex {
        rows: BTreeMap::new(),
        environments,
        visitors: Vec::new(),
        failures: Vec::new(),
    };
    for row in rows {
        if index.rows.insert(identity(row), row).is_some() {
            index
                .failures
                .push(format!("{:?} has two raw rows", identity(row)));
        }
    }
    let inputs = project["inputs"].as_array().expect("inputs");
    let matched: usize = inputs
        .iter()
        .zip(answers)
        .map(|(input, answer)| index.check_input(input, answer))
        .sum();
    if matched != index.rows.len() {
        index.failures.push(format!(
            "{} raw rows, {matched} of them accepted by the inputs",
            index.rows.len()
        ));
    }
    let mut failures = index.failures;
    check_aliases(&index.visitors, &mut failures);
    let verdict = if failures.is_empty() {
        Verdict::Passed
    } else {
        Verdict::Failed(failures.join("\n"))
    };
    Outcome::new(case, format!("raw[{part}]"), verdict)
}

/// ADR-0006 «Запись» п. 3 and §6 on ordinary traffic: every day with
/// `events_raw` rows is marked dirty, every such day at least two days before
/// `closed_before` (closed in any timezone) is built into `agg_day` by a
/// build that covered its latest dirty cursor, and no other day is either. Rows of `events_raw_staging` (staging environments,
/// diagnostics) dirty and build nothing: staging is not built into aggregates
/// (coordinator decision 2026-12-09, review 3-07 M1).
pub fn compare_days(
    case: &str,
    part: usize,
    days: &[(DayStage, Uuid, String)],
    closed_before: NaiveDate,
) -> Outcome {
    let with = |stage: DayStage| -> BTreeSet<(Uuid, &str)> {
        days.iter()
            .filter(|(at, _, _)| *at == stage)
            .map(|(_, environment, day)| (*environment, day.as_str()))
            .collect()
    };
    let (raw, dirty, built, stale) = (
        with(DayStage::Raw),
        with(DayStage::Dirty),
        with(DayStage::Built),
        with(DayStage::Stale),
    );
    let mut failures = Vec::new();
    for (environment, day) in &raw {
        if !dirty.contains(&(*environment, *day)) {
            failures.push(format!(
                "{environment} {day}: events_raw rows but no dirty_days row"
            ));
        }
        let date: NaiveDate = day.parse().expect("analytic_date");
        let closed = date + Days::new(2) <= closed_before;
        if closed && !built.contains(&(*environment, *day)) {
            failures.push(format!(
                "{environment} {day}: closed day not built into agg_day"
            ));
        }
        if closed && stale.contains(&(*environment, *day)) {
            failures.push(format!(
                "{environment} {day}: closed day's marker behind its dirty_days cursor"
            ));
        }
    }
    for (stage, marked) in [("dirty_days", &dirty), ("agg_day", &built)] {
        for (environment, day) in marked.difference(&raw) {
            failures.push(format!(
                "{environment} {day}: {stage} row without events_raw rows"
            ));
        }
    }
    let verdict = if failures.is_empty() {
        Verdict::Passed
    } else {
        Verdict::Failed(failures.join("\n"))
    };
    Outcome::new(case, format!("days[{part}]"), verdict)
}

/// Prints one line per outcome and fails unless every comparison passed.
pub fn summarize(outcomes: &[Outcome]) {
    let mut counts = BTreeMap::<&str, usize>::new();
    for outcome in outcomes {
        let (label, detail) = match &outcome.verdict {
            Verdict::Passed => ("PASS", String::new()),
            Verdict::Failed(detail) => ("FAIL", format!("\n{detail}")),
            Verdict::NotTested(reason, owner) => {
                ("NOT_TESTED", format!(" ({reason}; owner {owner})"))
            }
        };
        *counts.entry(label).or_default() += 1;
        eprintln!(
            "e2e-golden: {label} {} {}{detail}",
            outcome.case, outcome.what
        );
    }
    let count = |label: &str| counts.get(label).copied().unwrap_or(0);
    eprintln!(
        "e2e-golden: {} passed, {} failed (every report compared)",
        count("PASS"),
        count("FAIL")
    );
    eprintln!(
        "e2e-golden: {} not tested (named owners)",
        count("NOT_TESTED")
    );
    assert!(count("PASS") > 0, "nothing was compared");
    assert_eq!(count("FAIL"), 0, "golden comparisons failed");
}

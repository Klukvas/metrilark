//! `getRangeEstimate` through the chain (3-07 S8). No golden case asks for
//! an estimate, so every golden report of a kind the estimate covers is
//! asked again as `getRangeEstimate` with the same query, at the same
//! moment, and the answer must agree with the report's golden answer as
//! OpenAPI ties them («та же тройка пределов, что у отчёта»):
//! - a report answered 200 → estimate 200, `allowed: true`, no
//!   `limit_reason` or `allowed_period`;
//! - a report refused by a limit (`history_not_retained`,
//!   `raw_not_retained`, `range_too_large`) → estimate 200,
//!   `allowed: false`, `limit_reason` = the report's code, `allowed_period`
//!   = the report's `details.allowed_period` (both absent or equal);
//! - any other refusal → the estimate refuses the same way («те же 422 и
//!   404»), compared as golden compares an `Error`.
//!
//! The run fails unless both an allowed and a limited estimate were compared.
use super::chain::CaseRun;
use super::report::{Outcome, Verdict, comparable, mismatch, same};
use serde_json::{Map, Value, json};

/// Refusals of `ReportError` the estimate reports as `limit_reason`.
const LIMIT_CODES: [&str; 3] = [
    "history_not_retained",
    "raw_not_retained",
    "range_too_large",
];
/// Members of `RangeEstimate` (OpenAPI, `additionalProperties: false`).
const ESTIMATE_MEMBERS: [&str; 5] = [
    "report",
    "route",
    "allowed",
    "limit_reason",
    "allowed_period",
];
/// Marks the outcomes of this check (`coverage`).
const WHAT: &str = "range estimate of report#";

/// The `report` of an estimate for a golden operation; none for the
/// operations the estimate does not cover (realtime, portfolio).
fn report_kind(operation: &str) -> Option<&'static str> {
    match operation {
        "getOverviewReport" => Some("overview"),
        "getTimeseriesReport" => Some("timeseries"),
        "getBreakdownReport" => Some("breakdown"),
        "getGoalsReport" => Some("goals"),
        "getFunnelReport" => Some("funnel"),
        _ => None,
    }
}

/// The estimate of a golden report request: its query, the path
/// parameters (`dimension`, `funnel_id`) as query parameters, and `report`.
pub fn request(report: &Value) -> Option<Value> {
    let kind = report_kind(report["operation"].as_str().expect("operation"))?;
    let mut query: Map<String, Value> = report["query"].as_object().cloned().unwrap_or_default();
    for (key, value) in report["path"].as_object().into_iter().flatten() {
        query.insert(key.clone(), value.clone());
    }
    query.insert("report".into(), json!(kind));
    Some(json!({ "operation": "getRangeEstimate", "query": query }))
}

/// What the estimate must answer, from the report's golden answer: the
/// status, and either the estimate body or the `Error` body.
fn expected(kind: &str, golden: &Value) -> (u16, Value) {
    let status = u16::try_from(golden["status"].as_u64().unwrap_or(200)).expect("status");
    let response = &golden["response"];
    if status < 400 {
        return (200, json!({ "report": kind, "allowed": true }));
    }
    let code = response["code"].as_str().unwrap_or_default();
    if !LIMIT_CODES.contains(&code) {
        return (status, comparable(status, response));
    }
    let mut body = json!({ "report": kind, "allowed": false, "limit_reason": code });
    if let Some(period) = response["details"].get("allowed_period") {
        body["allowed_period"] = period.clone();
    }
    (200, body)
}

/// An estimate body as `expected` writes it: `route` checked against its
/// enum, then dropped (no golden says which route a report takes).
fn estimate_body(body: &Value) -> Result<Value, String> {
    let object = body.as_object().ok_or("not an object")?;
    if let Some(extra) = object
        .keys()
        .find(|key| !ESTIMATE_MEMBERS.contains(&key.as_str()))
    {
        return Err(format!("member {extra} is not in RangeEstimate"));
    }
    if !matches!(body["route"].as_str(), Some("aggregates" | "raw")) {
        return Err(format!("route {}", body["route"]));
    }
    let mut body = body.clone();
    body.as_object_mut().expect("object").remove("route");
    Ok(body)
}

/// The estimate's answer against what the report's golden answer requires.
pub fn compare(case: &str, index: usize, golden: &Value, (status, body): (u16, Value)) -> Outcome {
    let kind = report_kind(golden["request"]["operation"].as_str().expect("operation"))
        .expect("an estimated report");
    let (expected_status, expected_body) = expected(kind, golden);
    let actual = if status < 400 {
        estimate_body(&body)
    } else {
        Ok(comparable(status, &body))
    };
    let verdict = match actual {
        Err(problem) => Verdict::Failed(format!("{problem}\n{body}")),
        Ok(_) if status != expected_status => Verdict::Failed(format!(
            "status {status}, expected {expected_status}\n{body}"
        )),
        Ok(actual) if same(&expected_body, &actual) => Verdict::Passed,
        Ok(actual) => Verdict::Failed(mismatch(&expected_body, &actual)),
    };
    let label = expected_body["limit_reason"]
        .as_str()
        .or_else(|| expected_body["code"].as_str())
        .unwrap_or("allowed");
    Outcome::new(case, format!("{WHAT}{index} ({label})"), verdict)
}

/// The run's estimates: at least one allowed and one limited estimate was
/// compared, or the check ran idle.
pub fn coverage(outcomes: &[Outcome]) -> Outcome {
    let compared = |label: &str| {
        outcomes
            .iter()
            .filter(|outcome| outcome.what.starts_with(WHAT) && outcome.what.ends_with(label))
            .count()
    };
    let (allowed, limited) = (
        compared("(allowed)"),
        LIMIT_CODES
            .iter()
            .map(|code| compared(&format!("({code})")))
            .sum::<usize>(),
    );
    let verdict = if allowed > 0 && limited > 0 {
        Verdict::Passed
    } else {
        Verdict::Failed(format!("{allowed} allowed and {limited} limited estimates"))
    };
    Outcome::new(
        "all cases",
        format!("getRangeEstimate agreed with {allowed} allowed and {limited} limited reports"),
        verdict,
    )
}

impl CaseRun<'_> {
    /// The estimate of report `index`, asked right after the report at the
    /// same moment; none for realtime and portfolio.
    pub(super) async fn estimate(&self, index: usize, golden: &Value) -> Option<Outcome> {
        let request = request(&golden["request"])?;
        let answer = self.api.request(&request).await;
        Some(compare(&self.name, index, golden, answer))
    }
}

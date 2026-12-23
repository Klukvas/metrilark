//! Golden 37 (3-10 S7): `getPortfolioReport` of three projects in three
//! timezones, driven from the fixture JSON through the handler's functions.
//!
//! Every project of the case (`project` and `additional_projects[]`) is
//! planned by `plan_project`, each read day folded by `day_fold_of_events`
//! (F over the accepted events of that analytic day before the day's cut —
//! what the handler does for a raw day and what `agg_day`/`agg_dim_daily`
//! hold for a closed one), and the whole answer assembled by
//! `assemble_portfolio`. Not produced here: the worker's watermark (taken
//! from the expected `freshness.processed_until`, as e2e-golden takes it
//! from M − 31 s) and the outcome flush (the fixture's
//! `ingest_outcome_flushed_at`, else M, as fixtures/README says).
//! The whole response object is compared, numbers by value and instants as
//! instants.

use crate::goal_rows::GoalSpec;
use crate::goals::goal_dim_key;
use crate::golden_goals::{merged_gaps, raw_event};
use crate::golden_inputs::{input_events, project_history, timestamp};
use crate::golden_timeseries::normalized;
use crate::portfolio::{
    DayFold, PortfolioEnvelope, PortfolioRequest, PortfolioRow, ProjectFrame, assemble_portfolio,
    check_portfolio_history, day_fold_of_events, plan_project, project_numbers,
    validate_portfolio_query,
};
use crate::timeseries::ProjectDays;
use crate::timezone::resolve_report_timezone;
use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use metrilark_metrics::RawEvent;
use serde_json::Value;
use std::collections::BTreeMap;

const ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";

/// The TypeID of a fixture UUID (`metrilark_api::dto::typeid`).
fn typeid(prefix: &str, uuid: &str) -> String {
    let hex: String = uuid.chars().filter(|c| *c != '-').collect();
    let mut value = u128::from_str_radix(&hex, 16).expect("uuid");
    let mut chars = [b'0'; 26];
    for c in chars.iter_mut().rev() {
        *c = ALPHABET[(value & 31) as usize];
        value >>= 5;
    }
    format!("{prefix}_{}", std::str::from_utf8(&chars).expect("ASCII"))
}

fn date(value: &Value) -> Option<NaiveDate> {
    value.as_str().map(|d| d.parse().expect("date"))
}

/// Accepted events of one part's environment, accepted before `now`.
fn events(part: &Value, zone: Tz, environment: &str, now: DateTime<Utc>) -> Vec<RawEvent> {
    let name = part["project"]["timezone"].as_str().expect("timezone");
    input_events(part, zone)
        .iter()
        .filter(|input| input.environment == environment && input.accepted_at < now)
        .map(|input| raw_event(input, name))
        .collect()
}

fn primary_goal(project: &Value) -> Option<GoalSpec> {
    let id = project["primary_goal_id"].as_str()?;
    let goal = project["goals"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|goal| goal["id"] == id)
        .expect("primary goal is a project goal");
    Some(GoalSpec {
        goal_id: id.to_owned(),
        name: goal["name"].as_str().expect("goal name").to_owned(),
        key: goal_dim_key(&goal["match"]).expect("goal match"),
    })
}

fn row(part: &Value, req: &PortfolioRequest, environment: &str) -> PortfolioRow {
    let project = &part["project"];
    let zone_name = project["timezone"].as_str().expect("timezone");
    let zone: Tz = zone_name.parse().expect("zone");
    let frame = ProjectFrame {
        zone,
        first_analytic_date: date(&project["first_analytic_date"]),
        agg_floor: date(&project["agg_floor_date"]),
        raw_floor: date(&project["raw_floor_date"]),
    };
    let accepted = events(part, zone, environment, req.now);
    let history = project_history(part);
    let plan = plan_project(
        req,
        &frame,
        ProjectDays::new(&history, None),
        &BTreeMap::new(),
        &merged_gaps(part, environment),
    );
    let goal = primary_goal(project);
    let folds: BTreeMap<NaiveDate, DayFold> = plan
        .reads()
        .map(|day| {
            let cut = day.cut.unwrap_or(req.now);
            let of_day: Vec<RawEvent> = accepted
                .iter()
                .filter(|e| e.analytic_date == day.date && e.accepted_at < cut)
                .cloned()
                .collect();
            (
                day.date,
                day_fold_of_events(&of_day, goal.as_ref(), req.now),
            )
        })
        .collect();
    PortfolioRow {
        project_id: typeid("prj", project["project_id"].as_str().expect("id")),
        name: project["name"].as_str().expect("name").to_owned(),
        domain: project["domains"][0].as_str().map(str::to_owned),
        timezone: resolve_report_timezone(None, zone_name).expect("zone"),
        zone,
        history,
        last_accepted_at: accepted.iter().map(|e| e.accepted_at).max(),
        primary_goal_id: goal.as_ref().map(|g| g.goal_id.clone()),
        numbers: project_numbers(&plan, req.compare, &folds, goal),
        plan,
    }
}

fn produce(case: &Value, report: &Value) -> Value {
    let request = &report["request"];
    let query = &request["query"];
    let response = &report["response"];
    let now = timestamp(response, "generated_at");
    let parts: Vec<&Value> = std::iter::once(case)
        .chain(case["additional_projects"].as_array().into_iter().flatten())
        .collect();
    let zones: Vec<Tz> = parts
        .iter()
        .map(|p| {
            p["project"]["timezone"]
                .as_str()
                .expect("tz")
                .parse()
                .expect("tz")
        })
        .collect();
    let req = validate_portfolio_query(
        query["from"].as_str().expect("from"),
        query["to"].as_str().expect("to"),
        query["compare"].as_str(),
        &zones,
        now,
    )
    .expect("fixture query is valid");
    check_portfolio_history(
        req.period,
        parts.iter().map(|p| date(&p["project"]["agg_floor_date"])),
    )
    .expect("fixture period is retained");
    let environment = query["environment"].as_str().expect("environment");
    let rows: Vec<PortfolioRow> = parts.iter().map(|p| row(p, &req, environment)).collect();
    let flushed = case["project"]["ingest_outcome_flushed_at"]
        .as_str()
        .map(|_| timestamp(&case["project"], "ingest_outcome_flushed_at"))
        .unwrap_or(now);
    let envelope = PortfolioEnvelope {
        organization_id: typeid(
            "org",
            case["project"]["organization_id"].as_str().expect("org"),
        ),
        environment: environment.to_owned(),
        processed_until: response["freshness"]["processed_until"]
            .as_str()
            .map(|_| timestamp(&response["freshness"], "processed_until")),
        outcome_flushed_at: Some(flushed),
    };
    assemble_portfolio(&req, &envelope, &rows)
}

#[test]
fn golden_37_portfolio_in_three_timezones() {
    let case: Value = serde_json::from_str(include_str!(
        "../../../docs/contracts/fixtures/golden/37-portfolio-timezones.json"
    ))
    .expect("golden 37");
    let reports = case["expected"]["reports"].as_array().expect("reports");
    assert_eq!(reports.len(), 6);
    for (index, report) in reports.iter().enumerate() {
        assert_eq!(report["request"]["operation"], "getPortfolioReport");
        assert_eq!(
            normalized(&produce(&case, report)),
            normalized(&report["response"]),
            "37 report {index}"
        );
    }
}

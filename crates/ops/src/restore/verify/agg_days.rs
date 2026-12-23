//! Check 8: `agg_day` equals a recount from raw on 30 random closed days,
//! with the night verify's own reader and comparison (ADR-0006 §6).
//!
//! The days are drawn from raw, not from `agg_day`, so a closed day the
//! builder never stored fails as `missing_stored`. They are picked by a
//! seeded hash in ClickHouse, the seed being the restore's start, so a rerun
//! of the same restore checks the same days. Only days at or above each
//! project's raw floor qualify: below it raw is gone by retention.
use super::Outcome;
use crate::restore::cp_restore::{ProjectFloors, RestoreReader};
use chrono::{DateTime, Days, NaiveDate, TimeDelta, Utc};
use clickhouse::Client;
use metrilark_processing::builder::{
    ProjectDay, VerifyOutcome, compare_day, recompute_agg_day_snapshot, stored_agg_day,
};
use metrilark_processing::registry::RegistrySnapshot;
use serde_json::{Value, json};
use uuid::Uuid;

/// ADR-0008 п. 14: "на 30 случайных днях".
pub const AGG_DAYS: u64 = 30;
const SAMPLE_DAYS: &str = include_str!("sample_days.ch.sql");
const CLICKHOUSE_READ: &str = "agg_day_clickhouse_read";
/// UTC−12, the westernmost zone, ends analytic day D 36 h after D's UTC
/// midnight; no project's day closes later.
const LATEST_DAY_END_HOURS: i64 = 36;
/// One more day leaves the builder a cycle to store a day that just closed.
const BUILDER_SLACK_DAYS: u64 = 1;

/// The last day every project had closed, and the builder had had a cycle
/// to store, by `at`.
pub fn closed_for_every_project(at: DateTime<Utc>) -> Option<NaiveDate> {
    at.checked_sub_signed(TimeDelta::hours(LATEST_DAY_END_HOURS))?
        .date_naive()
        .checked_sub_days(Days::new(BUILDER_SLACK_DAYS))
}

/// A day with no raw left after the registry filter stores nothing either.
fn day_matches(outcome: &VerifyOutcome) -> bool {
    matches!(outcome, VerifyOutcome::Match | VerifyOutcome::MissingBoth)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DayVerdict {
    pub day: ProjectDay,
    pub outcome: VerifyOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AggDayEvidence {
    pub seed: String,
    pub days: Vec<DayVerdict>,
}

fn day_json(day: &ProjectDay) -> Value {
    json!({
        "project": day.project_id,
        "environment": day.environment_id,
        "day": day.analytic_date.to_string(),
    })
}

fn outcome_name(outcome: &VerifyOutcome) -> &'static str {
    match outcome {
        VerifyOutcome::Match => "match",
        VerifyOutcome::Mismatch { .. } => "mismatch",
        VerifyOutcome::MissingStored { .. } => "missing_stored",
        VerifyOutcome::MissingBoth => "missing_both",
    }
}

/// Fewer eligible days than 30 are all checked; zero sampled days (raw
/// has no eligible day) pass with `checked` 0. The details say how many.
pub fn agg_day(evidence: &AggDayEvidence) -> Outcome {
    let mismatched: Vec<Value> = evidence
        .days
        .iter()
        .filter(|verdict| !day_matches(&verdict.outcome))
        .map(|verdict| {
            let mut entry = day_json(&verdict.day);
            entry["outcome"] = outcome_name(&verdict.outcome).into();
            entry
        })
        .collect();
    let mut details = json!({
        "seed": evidence.seed,
        "wanted": AGG_DAYS,
        "checked": evidence.days.len(),
    });
    if mismatched.is_empty() {
        return Outcome::Passed(details);
    }
    details["mismatched"] = Value::Array(mismatched);
    Outcome::Failed {
        code: "agg_day_mismatch",
        details,
    }
}

/// The seeded sample of raw's closed days at or above the raw floors.
pub async fn sample_days(
    builder: &Client,
    seed: &str,
    last_closed: NaiveDate,
    floors: &[ProjectFloors],
) -> Result<Vec<ProjectDay>, clickhouse::error::Error> {
    #[derive(Debug, clickhouse::Row, serde::Deserialize)]
    struct Row {
        #[serde(with = "clickhouse::serde::uuid")]
        project_id: Uuid,
        #[serde(with = "clickhouse::serde::uuid")]
        environment_id: Uuid,
        #[serde(with = "clickhouse::serde::chrono::date")]
        analytic_date: NaiveDate,
    }
    let raw_floors: Vec<(Uuid, NaiveDate)> = floors
        .iter()
        .filter_map(|floor| floor.raw.map(|raw| (floor.project_id, raw)))
        .collect();
    let floor_projects: Vec<Uuid> = raw_floors.iter().map(|(project, _)| *project).collect();
    let floor_dates: Vec<String> = raw_floors
        .iter()
        .map(|(_, floor)| floor.to_string())
        .collect();
    let rows = builder
        .query(SAMPLE_DAYS)
        .param("seed", seed)
        .param("last_closed", last_closed.to_string())
        .param("floor_projects", floor_projects)
        .param("floor_dates", floor_dates)
        .param("limit", AGG_DAYS)
        .fetch_all::<Row>()
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| ProjectDay {
            project_id: row.project_id,
            environment_id: row.environment_id,
            analytic_date: row.analytic_date,
        })
        .collect())
}

/// One day: the stored row against a recount under the same registry the
/// builder filters raw with.
async fn verdict(
    builder: &Client,
    day: ProjectDay,
    registry: &RegistrySnapshot,
) -> Result<DayVerdict, &'static str> {
    let stored = stored_agg_day(builder, day)
        .await
        .map_err(|_| CLICKHOUSE_READ)?;
    let recomputed = recompute_agg_day_snapshot(builder, day, registry)
        .await
        .map_err(|_| CLICKHOUSE_READ)?;
    Ok(DayVerdict {
        day,
        outcome: compare_day(stored.as_ref(), recomputed.as_ref()),
    })
}

/// Check 8 end to end, under the ClickHouse `builder` login and the raw
/// floors of `cp_restore`; a failed read makes it unavailable.
pub async fn run_agg_day(
    builder: &Client,
    restore: &RestoreReader,
    registry: &RegistrySnapshot,
    seed: &str,
    last_closed: NaiveDate,
) -> Outcome {
    match restore.floors().await {
        Ok(floors) => run_agg_day_on(builder, &floors, registry, seed, last_closed).await,
        Err(error) => Outcome::Unavailable { code: error.0 },
    }
}

/// Check 8 once the floors are read: the part that reads ClickHouse, so a
/// test can run it without a control plane.
pub async fn run_agg_day_on(
    builder: &Client,
    floors: &[ProjectFloors],
    registry: &RegistrySnapshot,
    seed: &str,
    last_closed: NaiveDate,
) -> Outcome {
    let days = match sample_days(builder, seed, last_closed, floors).await {
        Ok(days) => days,
        Err(_) => {
            return Outcome::Unavailable {
                code: CLICKHOUSE_READ,
            };
        }
    };
    let mut verdicts = Vec::with_capacity(days.len());
    for day in days {
        match verdict(builder, day, registry).await {
            Ok(verdict) => verdicts.push(verdict),
            Err(code) => return Outcome::Unavailable { code },
        }
    }
    agg_day(&AggDayEvidence {
        seed: seed.to_owned(),
        days: verdicts,
    })
}

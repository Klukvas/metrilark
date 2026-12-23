//! Case 12 (`12-replay.json`, 3-07 S3) on the product paths that exist:
//! every input sent again right after itself with the same `received_at`
//! (`resend: interleaved`, offset 0), every packet written to ClickHouse at
//! least twice with another slicing (ADR-0006 «Проверка» п. 1, see
//! `chain::catch_up`), the exact membership of the accepted identity
//! `(environment_id, source_class, event_id, accepted_at)` in raw `FINAL`
//! with `ver = INT64_MAX − journal_seq`, and the «wrong MAX» negative
//! control.
//!
//! Not here: a full journal replay from the start (п. 4). The worker commits
//! every non-empty packet as `advancing` (`processing/src/journal/cycle.rs`),
//! which `journal.commit_processing` refuses below the processing
//! highwater; a cursor moved back can never commit (3-07 report, S3).
use super::case;
use super::chain::CaseRun;
use super::report::{self, Identity, Outcome, Verdict, mismatch, same};
use super::warehouse;
use chrono::{DateTime, Utc};
use metrilark_processing::BatchProfile;
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// Cases whose end runs the «wrong MAX» control: raw on several analytic
/// dates, the newest row on another date than the lost one.
pub const CONTROL_CASES: [&str; 3] = [
    "24-dst-comparison",
    "35-calendar-series",
    "52-daily-top-k-before-until",
];
/// A validated worker profile with packets of `rows`.
pub fn profile(rows: u32) -> BatchProfile {
    BatchProfile {
        max_rows: rows,
        ..BatchProfile::default()
    }
    .validated()
    .expect("batch profile")
}

/// Physical raw copies every accepted event must have (`chain::catch_up`).
pub const COPIES: u64 = 2;
/// Accepted identities already seen with [`COPIES`] physical rows.
pub type Seen = BTreeSet<Identity>;
const MEMBERSHIP: &str = include_str!("sql/membership.ch.sql");
const COPIES_SQL: &str = include_str!("sql/copies.ch.sql");
const RAW_DATES: &str = include_str!("sql/raw_dates.ch.sql");
const DROP_PARTITION: &str = include_str!("sql/drop_partition.ch.sql");
const MAX_POSITION: &str = include_str!("sql/max_position.ch.sql");

/// One raw row by its accepted identity, journal position and `ver`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, clickhouse::Row)]
pub struct Member {
    #[serde(with = "clickhouse::serde::uuid")]
    pub project_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    pub environment_id: Uuid,
    pub source_class: String,
    pub event_id: String,
    pub accepted_micros: i64,
    pub journal_txid: u64,
    pub journal_seq: i64,
    pub ver: u64,
}

impl Member {
    pub fn identity(&self) -> Identity {
        (
            self.environment_id,
            self.source_class.clone(),
            self.event_id.clone(),
            self.accepted_micros,
        )
    }
}

pub async fn membership(projects: &[Uuid]) -> Vec<Member> {
    warehouse::admin()
        .query(MEMBERSHIP)
        .param("projects", projects)
        .fetch_all()
        .await
        .expect("raw membership")
}

#[derive(Debug, Deserialize, clickhouse::Row)]
struct Copies {
    #[serde(with = "clickhouse::serde::uuid")]
    environment_id: Uuid,
    source_class: String,
    event_id: String,
    accepted_micros: i64,
    copies: u64,
}

#[derive(Debug, Deserialize, clickhouse::Row)]
struct RawDate {
    day: String,
    last: (u64, i64),
}

#[derive(Debug, Deserialize, clickhouse::Row)]
struct Position {
    journal_txid: u64,
    journal_seq: i64,
    accepted_micros: i64,
}

/// The answer the procedure expects to a resend of an input whose first
/// answer is `expected` (README case 12 «ingest_on_resend»): an accepted
/// event becomes a duplicate (its `accepted_at`, where the format has one,
/// stays the original's) without flags; every other result is unchanged.
pub fn resend_expectation(expected: &Value) -> Value {
    let mut again = expected.clone();
    if let Some(results) = again["results"].as_array_mut() {
        for result in results.iter_mut().filter(|r| r["status"] == "accepted") {
            let object = result.as_object_mut().expect("result object");
            object.insert("status".into(), "duplicate".into());
            object.remove("flags");
        }
    }
    again
}

pub fn compare_resend(case: &str, part: usize, expected: &[Value], resends: &[Value]) -> Outcome {
    let failures: Vec<String> = expected
        .iter()
        .zip(resends)
        .map(|(expected, actual)| (resend_expectation(expected), actual))
        .filter(|(expected, actual)| !same(expected, actual))
        .map(|(expected, actual)| {
            format!("seq {}: {}", expected["seq"], mismatch(&expected, actual))
        })
        .collect();
    let verdict = if expected.len() != resends.len() {
        Verdict::Failed(format!(
            "{} resends for {} inputs",
            resends.len(),
            expected.len()
        ))
    } else if failures.is_empty() {
        Verdict::Passed
    } else {
        Verdict::Failed(failures.join("\n"))
    };
    Outcome::new(case, format!("resend[{part}]"), verdict)
}

/// Rows of `before` missing from `after`, and rows of `after` not in `before`.
fn difference(before: &[Member], after: &[Member]) -> (Vec<Member>, Vec<Member>) {
    let before_set: BTreeSet<&Member> = before.iter().collect();
    let after_set: BTreeSet<&Member> = after.iter().collect();
    (
        before_set
            .difference(&after_set)
            .map(|m| (*m).clone())
            .collect(),
        after_set
            .difference(&before_set)
            .map(|m| (*m).clone())
            .collect(),
    )
}

/// Raw `FINAL` against the identities ingestion accepted (`expected`, built
/// from the answers, never from raw): none missing, none extra, none twice,
/// `ver = INT64_MAX − journal_seq` on every row.
pub fn membership_failures(expected: &BTreeSet<Identity>, rows: &[Member]) -> Vec<String> {
    let actual: BTreeSet<Identity> = rows.iter().map(Member::identity).collect();
    let mut failures: Vec<String> = expected
        .difference(&actual)
        .map(|identity| format!("missing {identity:?}"))
        .chain(
            actual
                .difference(expected)
                .map(|identity| format!("extra {identity:?}")),
        )
        .collect();
    if actual.len() != rows.len() {
        failures.push(format!(
            "{} rows for {} accepted identities",
            rows.len(),
            actual.len()
        ));
    }
    for member in rows {
        let expected_ver = u64::try_from(i64::MAX - member.journal_seq).expect("ver");
        if member.ver != expected_ver {
            failures.push(format!("ver {} of {member:?}", member.ver));
        }
    }
    failures
}

fn verdict(failures: Vec<String>) -> Verdict {
    if failures.is_empty() {
        Verdict::Passed
    } else {
        Verdict::Failed(failures.join("\n"))
    }
}

/// Identities with fewer than [`COPIES`] physical rows that were never seen
/// with [`COPIES`]: an `OPTIMIZE FINAL` (`faults`) merges copies already
/// counted.
pub async fn copies_short(projects: &[Uuid], seen: &mut Seen) -> Vec<String> {
    let rows: Vec<Copies> = warehouse::admin()
        .query(COPIES_SQL)
        .param("projects", projects)
        .fetch_all()
        .await
        .expect("raw copies");
    let key = |row: &Copies| {
        (
            row.environment_id,
            row.source_class.clone(),
            row.event_id.clone(),
            row.accepted_micros,
        )
    };
    seen.extend(rows.iter().filter(|row| row.copies >= COPIES).map(key));
    rows.iter()
        .filter(|row| !seen.contains(&key(row)))
        .map(|row| {
            format!(
                "{} {} {} {}: {} copies",
                row.environment_id, row.source_class, row.event_id, row.accepted_micros, row.copies
            )
        })
        .collect()
}

impl CaseRun<'_> {
    pub(super) fn projects(&self) -> Vec<Uuid> {
        self.tenants.iter().map(|tenant| tenant.project).collect()
    }

    /// Every identity ingestion accepted in the case, from its answers.
    pub(super) fn accepted_identities(&self) -> BTreeSet<Identity> {
        case::parts(&self.case)
            .iter()
            .zip(&self.tenants)
            .zip(&self.answers)
            .flat_map(|((project, tenant), answers)| {
                let environments: BTreeMap<String, Uuid> = tenant
                    .environments
                    .iter()
                    .map(|(name, (id, _))| (name.clone(), *id))
                    .collect();
                report::accepted_identities(project, &environments, answers)
            })
            .collect()
    }

    /// At the end of a case (every input processed): each raw row once in
    /// `FINAL` with its `ver`, each accepted event written at least
    /// [`COPIES`] times (also counted before every `OPTIMIZE FINAL`).
    pub(super) async fn replay_end(&mut self) -> Vec<Outcome> {
        let projects = self.projects();
        let members = membership(&projects).await;
        let expected = self.accepted_identities();
        let mut short = std::mem::take(&mut self.faults.short_copies);
        short.extend(copies_short(&projects, &mut self.faults.seen).await);
        vec![
            Outcome::new(
                &self.name,
                "raw FINAL: one row per accepted identity, ver = INT64_MAX − journal_seq".into(),
                verdict(membership_failures(&expected, &members)),
            ),
            Outcome::new(
                &self.name,
                format!("every accepted event written {COPIES}+ times"),
                verdict(short),
            ),
        ]
    }

    /// ADR-0006 §10, negative control «wrong MAX»: ClickHouse lost an older
    /// raw partition while its newest row survived, so the MAX of the
    /// surviving raw positions is the journal cursor and a restart from it
    /// replays nothing. The membership check must report exactly the lost
    /// rows as missing.
    pub(super) async fn wrong_max_control(&mut self, at: DateTime<Utc>) -> Outcome {
        let projects = self.projects();
        let before = membership(&projects).await;
        let dates: Vec<RawDate> = warehouse::admin()
            .query(RAW_DATES)
            .param("projects", &projects)
            .fetch_all()
            .await
            .expect("raw dates");
        let newest = dates.iter().map(|date| date.last).max();
        let lost = dates
            .iter()
            .find(|date| Some(date.last) != newest)
            .unwrap_or_else(|| panic!("{}: one raw date only, no «wrong MAX» control", self.name));
        warehouse::admin()
            .query(DROP_PARTITION)
            .param("partition", lost.day.replace('-', ""))
            .execute()
            .await
            .expect("drop a raw partition");
        let (dropped, _) = difference(&before, &membership(&projects).await);
        let wrong_max: Position = warehouse::admin()
            .query(MAX_POSITION)
            .param("projects", &projects)
            .fetch_one()
            .await
            .expect("max raw position");
        let cursor: (Option<String>, Option<i64>, Option<DateTime<Utc>>) = sqlx::query_as(
            "SELECT txid::text, seq, accepted_at FROM journal.journal_cursor WHERE singleton",
        )
        .fetch_one(&self.journal_admin)
        .await
        .expect("journal cursor");
        let max_is_cursor = cursor
            == (
                Some(wrong_max.journal_txid.to_string()),
                Some(wrong_max.journal_seq),
                DateTime::from_timestamp_micros(wrong_max.accepted_micros),
            );
        self.catch_up(at).await;
        let after = membership(&projects).await;
        let (missing, extra) = difference(&before, &after);
        let caught = !membership_failures(&self.accepted_identities(), &after).is_empty();
        let verdict = if max_is_cursor
            && !dropped.is_empty()
            && caught
            && missing == dropped
            && extra.is_empty()
        {
            Verdict::Passed
        } else {
            Verdict::Failed(format!(
                "MAX is the cursor: {max_is_cursor}; caught: {caught}; missing {} of {} lost; {} extra",
                missing.len(),
                dropped.len(),
                extra.len()
            ))
        };
        Outcome::new(
            &self.name,
            format!("control: restart from the raw MAX misses {}", lost.day),
            verdict,
        )
    }
}

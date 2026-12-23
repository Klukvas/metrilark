//! What a portfolio's `collection.status` reads in the control plane, as
//! fixtures/README.md («Часы и момент отчёта») sets it before a report at M
//! (3-10 S7). The harness's ingestion router has no outcome reporter, so
//! neither table is written by the chain itself:
//! - `ingest_outcome_flush` — flushed at M, unless the case pins
//!   `project.ingest_outcome_flushed_at`;
//! - `ingest_last` — the latest acceptance of every environment and source
//!   class up to M, from the rows the chain put in raw (inputs ingestion
//!   accepted, at their `received_at`).
//!
//! No golden case pins `ingest_outcome_flushed_at`, so the first rule of
//! `collection.status` (`check_unavailable`: no flush for 180 s, OpenAPI
//! `PortfolioProject`) is asked of every golden portfolio report again
//! (3-07 S8): with the flush exactly 180 s before M the answer is golden's,
//! with the flush 1 µs earlier it is golden's with every project's status
//! `check_unavailable`. The flush then returns to M.
use super::case;
use super::chain::CaseRun;
use super::control::Tenant;
use super::report::{self, Outcome};
use super::warehouse;
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::collections::BTreeMap;
use uuid::Uuid;

/// The harness's one ingestion instance.
const INSTANCE: &str = "e2e-golden";

/// Marks the outcomes of the stale-flush check (`coverage`).
const STALE_WHAT: &str = "with the outcome flush";
/// `check_unavailable` once no instance flushed for longer than this.
const FLUSH_STALE_AFTER: Duration = Duration::seconds(180);

async fn flush_outcomes(admin: &PgPool, case: &Value, at: DateTime<Utc>) {
    let pinned = &case["project"]["ingest_outcome_flushed_at"];
    let flushed = if pinned.is_null() {
        at
    } else {
        case::instant(pinned, "project.ingest_outcome_flushed_at")
    };
    flush_at(admin, flushed).await;
}

async fn flush_at(admin: &PgPool, flushed: DateTime<Utc>) {
    sqlx::query(
        "INSERT INTO public.ingest_outcome_flush (instance_id, flushed_at) VALUES ($1, $2) \
         ON CONFLICT (instance_id) DO UPDATE SET flushed_at = EXCLUDED.flushed_at",
    )
    .bind(INSTANCE)
    .bind(flushed)
    .execute(admin)
    .await
    .expect("ingest_outcome_flush");
}

/// (environment, source class) → the latest `accepted_at` up to `at`.
async fn last_accepted(
    project: Uuid,
    at: DateTime<Utc>,
) -> BTreeMap<(Uuid, String), DateTime<Utc>> {
    let mut latest: BTreeMap<(Uuid, String), DateTime<Utc>> = BTreeMap::new();
    for row in warehouse::raw_rows(project).await {
        let accepted = DateTime::from_timestamp_micros(row.accepted_micros).expect("accepted_at");
        if accepted > at {
            continue;
        }
        let entry = latest
            .entry((row.environment_id, row.source_class))
            .or_insert(accepted);
        *entry = (*entry).max(accepted);
    }
    latest
}

/// Both tables as of M for every project of the case.
pub async fn seed(admin: &PgPool, case: &Value, tenants: &[Tenant], at: DateTime<Utc>) {
    flush_outcomes(admin, case, at).await;
    for tenant in tenants {
        for ((environment, source_class), accepted) in last_accepted(tenant.project, at).await {
            sqlx::query(
                "INSERT INTO public.ingest_last (project_id, environment_id, source_class, last_accepted_at) \
                 VALUES ($1, $2, $3, $4) ON CONFLICT (project_id, environment_id, source_class) \
                 DO UPDATE SET last_accepted_at = EXCLUDED.last_accepted_at",
            )
            .bind(tenant.project)
            .bind(environment)
            .bind(source_class)
            .bind(accepted)
            .execute(admin)
            .await
            .expect("ingest_last");
        }
    }
}

/// A golden portfolio answer with every project's collection status
/// `check_unavailable`, nothing else changed.
fn unavailable(golden: &Value) -> Value {
    let mut golden = golden.clone();
    for project in golden["response"]["projects"]
        .as_array_mut()
        .into_iter()
        .flatten()
    {
        project["collection"]["status"] = json!("check_unavailable");
    }
    golden
}

impl CaseRun<'_> {
    /// Portfolio report `index` at M asked again with the flush at the
    /// 180 s edge and just past it; the flush is then seeded again at M.
    pub(super) async fn stale_flush(
        &self,
        index: usize,
        golden: &Value,
        at: DateTime<Utc>,
    ) -> Vec<Outcome> {
        let edge = at - FLUSH_STALE_AFTER;
        let past = edge - Duration::microseconds(1);
        let mut outcomes = Vec::new();
        for (flushed, expected, label) in [
            (edge, golden.clone(), "180 s ago"),
            (past, unavailable(golden), "more than 180 s ago"),
        ] {
            flush_at(&self.control_admin, flushed).await;
            let answer = self.api.request(&golden["request"]).await;
            let mut outcome = report::compare(&self.name, index, &expected, answer);
            outcome.what = format!("report#{index} {STALE_WHAT} {label}");
            outcomes.push(outcome);
        }
        seed(&self.control_admin, &self.case, &self.tenants, at).await;
        outcomes
    }
}

/// The run asked at least one portfolio with a stale flush, or the check
/// ran idle.
pub fn coverage(outcomes: &[Outcome]) -> Outcome {
    let asked = outcomes
        .iter()
        .filter(|outcome| {
            outcome
                .what
                .ends_with(&format!("{STALE_WHAT} more than 180 s ago"))
        })
        .count();
    let verdict = if asked > 0 {
        report::Verdict::Passed
    } else {
        report::Verdict::Failed("no portfolio report was asked with a stale flush".into())
    };
    Outcome::new(
        "all cases",
        format!("collection.status check_unavailable in {asked} portfolio reports"),
        verdict,
    )
}

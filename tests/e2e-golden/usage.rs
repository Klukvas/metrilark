//! `expected.usage` against the usage ledger and `quota_usage` (3-07 S2;
//! fixtures/README.md «expected.usage[]», card 3-07, gate m3-34).
//!
//! The ledger is the product cycle (`metrilark_metering::CyclePools`) under
//! its own logins, `ledger_journal` and `ledger_writer`; `quota_usage` is
//! what the case's own budget sampler counted. Both are read per environment
//! and UTC month: accepted is every accepted event, billable the accepted
//! production events of `bill_class = billable` (ADR-0004 п. 1, metering.md
//! «Учтено за окно»: ledger, open hours, `late` and `correction`, no credit).
use super::report::{Outcome, Verdict, mismatch, same};
use chrono::{DateTime, Datelike, Months, TimeZone, Utc};
use metrilark_metering::{CycleOutcome, CyclePools};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use std::collections::BTreeMap;
use std::time::Duration;
use uuid::Uuid;

/// Ledger cycles of one catch-up before it is a failure.
const LEDGER_CYCLES: usize = 200;
/// How long the budget sampler may take to count the journal's last row.
const SAMPLER_WAIT: Duration = Duration::from_secs(60);

/// (environment, `period_utc`) → (accepted, billable).
pub type Usage = BTreeMap<(String, String), (i64, i64)>;

/// The CP ledger cursor at the journal's bottom, in the journal cursor's
/// origin. No product step creates it before 4-07 (restore/bootstrap
/// tooling); the 3-03 live tests seed it the same way.
pub async fn seed_ledger_cursor(control_admin: &PgPool, journal_admin: &PgPool) {
    let origin = sqlx::query(
        "SELECT dataset_id, activation_id, epoch FROM journal.journal_cursor WHERE txid IS NULL",
    )
    .fetch_one(journal_admin)
    .await
    .expect("a bootstrapped journal cursor at the bottom");
    sqlx::query(
        "INSERT INTO public.ledger_cursor (dataset_id,activation_id,epoch,txid,seq,sealed_until) \
         VALUES ($1,$2,$3,NULL,NULL,NULL)",
    )
    .bind(origin.get::<Uuid, _>(0))
    .bind(origin.get::<Uuid, _>(1))
    .bind(origin.get::<i32, _>(2))
    .execute(control_admin)
    .await
    .expect("ledger cursor");
}

/// Ledger cycles until the ledger cursor equals the worker's journal cursor
/// and every hour the worker's `processed_until` closed is sealed.
pub async fn run_ledger(case: &str, pools: &CyclePools) {
    for _ in 0..LEDGER_CYCLES {
        match pools.run_once().await {
            Ok(CycleOutcome::CaughtUp) => return,
            Ok(CycleOutcome::Applied) => {}
            Ok(CycleOutcome::Idle) => {
                panic!("{case}: the ledger is behind the journal cursor yet reads no rows")
            }
            Err(error) => panic!("{case}: ledger cycle: {error}"),
        }
    }
    panic!("{case}: the ledger did not catch up in {LEDGER_CYCLES} cycles");
}

/// What the ledger accounted for the environments of one project.
pub async fn ledger_usage(control_admin: &PgPool, environments: &BTreeMap<Uuid, String>) -> Usage {
    let ids: Vec<Uuid> = environments.keys().copied().collect();
    let rows = sqlx::query(
        "SELECT environment_id, to_char(hour_utc AT TIME ZONE 'UTC', 'YYYY-MM'), \
                sum(units)::bigint, \
                (sum(units) FILTER (WHERE env_kind = 'production' AND bill_class = 'billable'))::bigint \
         FROM (SELECT environment_id, hour_utc, env_kind, bill_class, units FROM public.usage_ledger \
               UNION ALL SELECT environment_id, hour_utc, env_kind, bill_class, units FROM public.usage_open \
               UNION ALL SELECT environment_id, hour_utc, env_kind, bill_class, units \
                 FROM public.usage_adjustment WHERE kind IN ('late','correction')) AS accounted \
         WHERE environment_id = ANY($1) \
         GROUP BY 1, 2",
    )
    .bind(&ids)
    .fetch_all(control_admin)
    .await
    .expect("ledger usage");
    rows.into_iter()
        .map(|row| {
            let environment = &environments[&row.get::<Uuid, _>(0)];
            let billable: Option<i64> = row.get(3);
            (
                (environment.clone(), row.get(1)),
                (row.get(2), billable.unwrap_or(0)),
            )
        })
        .collect()
}

/// Waits until the budget sampler's cursor has passed the journal's last
/// row: every accepted event so far is in `quota_usage`.
pub async fn await_sampler(case: &str, journal_admin: &PgPool) {
    let deadline = tokio::time::Instant::now() + SAMPLER_WAIT;
    loop {
        let counted: bool = sqlx::query_scalar(
            "SELECT NOT EXISTS (SELECT FROM journal.event e WHERE NOT EXISTS \
               (SELECT FROM journal.sampler_cursor c WHERE (c.txid, c.seq) >= (e.txid, e.seq)))",
        )
        .fetch_one(journal_admin)
        .await
        .expect("sampler cursor");
        if counted {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{case}: the budget sampler did not count the journal within {SAMPLER_WAIT:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// `journal.quota_usage.env_kind` of a fixture environment key.
pub fn env_kind(environment: &str) -> i16 {
    match environment {
        "production" => 1,
        "staging" => 2,
        other => panic!("unknown environment key {other}"),
    }
}

/// The calendar month (UTC) of an instant, as `period_utc`.
pub fn period(at: DateTime<Utc>) -> String {
    at.format("%Y-%m").to_string()
}

/// `quota_usage` of one project and UTC month by environment. Read when the
/// month's last input is counted: the sampler later drops hours older than
/// 62 days before its clock (metering.md, ADR-0008 п. 1), which is retention,
/// not a different count.
pub async fn quota_month(
    journal_admin: &PgPool,
    project: Uuid,
    month: DateTime<Utc>,
    environments: &BTreeMap<i16, String>,
) -> Usage {
    let start = Utc
        .with_ymd_and_hms(month.year(), month.month(), 1, 0, 0, 0)
        .single()
        .expect("month start");
    let end = start + Months::new(1);
    let rows = sqlx::query(
        "SELECT env_kind, sum(count)::bigint, \
                (sum(count) FILTER (WHERE env_kind = 1 AND bill_class = 1))::bigint \
         FROM journal.quota_usage \
         WHERE project_id = $1 AND hour_utc >= $2 AND hour_utc < $3 \
         GROUP BY 1",
    )
    .bind(project)
    .bind(start)
    .bind(end)
    .fetch_all(journal_admin)
    .await
    .expect("quota_usage");
    rows.into_iter()
        .map(|row| {
            let kind: i16 = row.get(0);
            let environment = environments
                .get(&kind)
                .unwrap_or_else(|| panic!("quota_usage env_kind {kind} of no fixture environment"));
            let billable: Option<i64> = row.get(2);
            (
                (environment.clone(), period(start)),
                (row.get(1), billable.unwrap_or(0)),
            )
        })
        .collect()
}

/// `expected.usage[]` as rows sorted by environment and month.
fn rows(usage: &Usage) -> Value {
    Value::Array(
        usage
            .iter()
            .map(|((environment, period), (accepted, billable))| {
                json!({
                    "environment": environment,
                    "period_utc": period,
                    "accepted": accepted,
                    "billable": billable,
                })
            })
            .collect(),
    )
}

fn expected_usage(expected: &Value) -> Usage {
    expected
        .as_array()
        .expect("expected.usage")
        .iter()
        .map(|row| {
            let text = |field: &str| row[field].as_str().expect(field).to_owned();
            let count = |field: &str| row[field].as_i64().expect(field);
            (
                (text("environment"), text("period_utc")),
                (count("accepted"), count("billable")),
            )
        })
        .collect()
}

/// The whole `expected.usage` of one part against one source.
pub fn compare(case: &str, part: usize, source: &str, expected: &Value, actual: &Usage) -> Outcome {
    let expected_rows = expected_usage(expected);
    assert_eq!(
        expected_rows.len(),
        expected.as_array().map_or(0, Vec::len),
        "{case}: expected.usage repeats an (environment, period_utc)"
    );
    let (expected, actual) = (rows(&expected_rows), rows(actual));
    let verdict = if same(&expected, &actual) {
        Verdict::Passed
    } else {
        Verdict::Failed(mismatch(&expected, &actual))
    };
    Outcome::new(case, format!("usage[{part}] {source}"), verdict)
}

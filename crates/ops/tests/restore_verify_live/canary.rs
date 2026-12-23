//! Exercise the real staging table and the builder account.
use super::fixture::{admin, login};
use chrono::{TimeDelta, TimeZone, Utc};
use metrilark_ops::restore::verify::{Canary, Outcome, run_canary};
use uuid::Uuid;

const SEED: &str = "INSERT INTO metrilark.events_raw_staging (project_id, environment_id, event_id, occurred_at, accepted_at, analytic_date, source_class, bill_class, name) SELECT {project:UUID}, {environment:UUID}, concat('mlk_restore_', toString(intDiv({base:Int64}, 60) + toInt64(number))), toDateTime({base:Int64} + number * 60, 'UTC'), toDateTime({base:Int64} + number * 60, 'UTC'), toDate('2031-03-04'), 'trusted_server', 'diagnostic', 'restore_canary' FROM numbers({first:UInt64}, {n:UInt64})";

async fn seed(probe: Canary, first: u64, n: u64) {
    admin()
        .query(SEED)
        .param("project", probe.project)
        .param("environment", probe.environment)
        .param("base", probe.started_at.timestamp())
        .param("first", first)
        .param("n", n)
        .execute()
        .await
        .expect("seed minutes");
}

#[tokio::test]
#[ignore = "requires the disposable ClickHouse fixture"]
async fn canary_finds_a_missing_minute_and_excludes_another_project() {
    let probe = Canary {
        project: Uuid::new_v4(),
        environment: Uuid::new_v4(),
        started_at: Utc.with_ymd_and_hms(2031, 3, 4, 12, 0, 0).single().unwrap(),
    };
    let end = probe.started_at + TimeDelta::hours(1);
    let builder = login("builder");
    seed(probe, 0, 59).await;
    seed(
        Canary {
            project: Uuid::new_v4(),
            ..probe
        },
        59,
        1,
    )
    .await;
    assert!(matches!(
        run_canary(&builder, probe, end).await,
        Outcome::Failed {
            code: "canary_mismatch",
            ..
        }
    ));
    seed(probe, 59, 1).await;
    let outcome = run_canary(&builder, probe, end).await;
    assert!(outcome.passed(), "{outcome:?}");
}

//! Check 6: the journal's three epochs, the control plane's ledger cursor and
//! the NEWEST ClickHouse checkpoint of the worker's stream name one epoch.
use super::fixture::{clean_slate, env, ingest_checkpoint, login};
use chrono::{Duration, Utc};
use metrilark_ops::restore::verify::{Outcome, run_epochs_with};
use sqlx::postgres::PgPoolOptions;

const STREAM: &str = "journal";

async fn journal() -> sqlx::PgPool {
    PgPoolOptions::new()
        .max_connections(1)
        .connect(&env("METRILARK_S23B_JOURNAL_FAILOVER_URL"))
        .await
        .expect("failover login")
}

async fn run(ledger_epoch: Option<i32>) -> Outcome {
    let pool = journal().await;
    let outcome = run_epochs_with(&pool, Ok(ledger_epoch), &login("builder"), STREAM).await;
    pool.close().await;
    outcome
}

fn failed_code(outcome: &Outcome) -> Option<&'static str> {
    match outcome {
        Outcome::Failed { code, .. } => Some(code),
        _ => None,
    }
}

#[tokio::test]
#[ignore = "needs the throwaway ClickHouse and journal of this file's header"]
async fn restore_verify_epochs_read_the_newest_checkpoint_of_the_stream() {
    clean_slate().await;
    let now = Utc::now();
    // An older row of another epoch must not count: the builder's source is the newest.
    ingest_checkpoint(STREAM, 2, now - Duration::minutes(30)).await;
    ingest_checkpoint(STREAM, 1, now - Duration::minutes(5)).await;
    // Another stream's newer row is not this stream's.
    ingest_checkpoint("other", 3, now).await;
    match run(Some(1)).await {
        Outcome::Passed(details) => {
            assert_eq!(details["journal_meta"], 1);
            assert_eq!(details["clickhouse"], 1);
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
#[ignore = "needs the throwaway ClickHouse and journal of this file's header"]
async fn restore_verify_epochs_fail_when_the_stores_name_different_epochs() {
    clean_slate().await;
    let now = Utc::now();
    ingest_checkpoint(STREAM, 1, now - Duration::minutes(30)).await;
    ingest_checkpoint(STREAM, 2, now - Duration::minutes(5)).await;
    assert_eq!(failed_code(&run(Some(1)).await), Some("epochs_disagree"));

    // A ledger cursor of another epoch is as wrong as a checkpoint of one.
    clean_slate().await;
    ingest_checkpoint(STREAM, 1, now).await;
    assert_eq!(failed_code(&run(Some(2)).await), Some("epochs_disagree"));
}

#[tokio::test]
#[ignore = "needs the throwaway ClickHouse and journal of this file's header"]
async fn restore_verify_epochs_fail_without_a_checkpoint_or_a_ledger_cursor() {
    clean_slate().await;
    assert_eq!(
        failed_code(&run(Some(1)).await),
        Some("clickhouse_checkpoint_missing")
    );
    ingest_checkpoint(STREAM, 1, Utc::now()).await;
    assert_eq!(failed_code(&run(None).await), Some("ledger_cursor_missing"));
}

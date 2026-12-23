//! R3 on the real LOGIN: bottom is an unbounded lower position, whereas
//! a missing timestamp preserves the real tuple boundary.
use crate::fixture::{
    Rows, accepted, await_cycle, exec_ok, hour_start, insert, lanes, now, organization, reset,
    sampler_cursor, settle,
};
use crate::sampler::Sampler;
use chrono::Duration as Span;
use metrilark_ingestion::budget_sampler::Lane;
use std::time::Duration;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn empty_bottom_remains_bottom_with_no_accounting() {
    let admin = reset().await;
    let sampler = Sampler::plain("e6-r3-empty");
    await_cycle(&admin, Duration::from_secs(10)).await;
    assert_eq!(sampler_cursor(&admin).await, Some(None));
    assert!(accepted(&admin).await.is_empty());
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM journal.quota_usage")
        .fetch_one(&admin)
        .await
        .expect("raw quota count");
    assert_eq!(count, 0);
    sampler.stop().await.expect("stop");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn bottom_reads_first_101_even_before_the_current_hour() {
    let admin = reset().await;
    exec_ok(&admin, "SELECT setval('journal.event_seq', 100)").await;
    let row = Rows::new(
        organization(1),
        Lane::Main,
        300,
        hour_start(&admin).await - Span::minutes(30),
    );
    let position = insert(&admin, &[row]).await;
    assert_eq!(position.1, 101);
    let sampler = Sampler::plain("e6-r3-first");
    settle(&admin, &position).await;
    assert_eq!(accepted(&admin).await, lanes(&[row]));
    await_cycle(&admin, Duration::from_secs(5)).await;
    assert_eq!(accepted(&admin).await, lanes(&[row]), "no replay");
    sampler.stop().await.expect("stop");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn a_missing_lower_timestamp_keeps_the_tuple_boundary() {
    let admin = reset().await;
    let counted = Rows::new(organization(1), Lane::Main, 400, now(&admin).await);
    let first = insert(&admin, &[counted]).await;
    let sampler = Sampler::plain("e6-r3-missing");
    settle(&admin, &first).await;
    sampler.stop().await.expect("stop");
    // Retention removed the exact lower row. Sc still proves what was counted.
    exec_ok(&admin, "DELETE FROM journal.event").await;
    let next = Rows::new(
        organization(1),
        Lane::Main,
        700,
        hour_start(&admin).await - Span::minutes(20),
    );
    let position = insert(&admin, &[next]).await;
    // Recount uses processed+(J,Sc]; the removed row is represented by J/processed.
    sqlx::query("UPDATE journal.journal_cursor SET txid = $1::xid8, seq = $2, certificate_kind = 'processed', closed_h = $1::xid8, timestamp_state = 'restored_missing', accepted_at = NULL")
        .bind(&first.0).bind(first.1).execute(&admin).await.expect("missing J timestamp");
    crate::fixture::set_processed(&admin, organization(1), Lane::Main, counted.total()).await;
    let restarted = Sampler::plain("e6-r3-missing");
    settle(&admin, &position).await;
    assert_eq!(accepted(&admin).await, lanes(&[counted, next]));
    restarted.stop().await.expect("stop");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn an_ordinary_lower_row_does_not_prune_an_older_suffix_timestamp() {
    let admin = reset().await;
    let counted = Rows::new(organization(1), Lane::Main, 400, now(&admin).await);
    let first = insert(&admin, &[counted]).await;
    let sampler = Sampler::plain("e6-r3-ordinary");
    settle(&admin, &first).await;
    let late = Rows::new(
        organization(1),
        Lane::Main,
        700,
        hour_start(&admin).await - Span::minutes(20),
    );
    let position = insert(&admin, &[late]).await;
    settle(&admin, &position).await;
    assert_eq!(accepted(&admin).await, lanes(&[counted, late]));
    sampler.stop().await.expect("stop");
}

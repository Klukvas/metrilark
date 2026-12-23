//! Live `PgOutcomeSink` against a migrated control-plane copy under `cp_ingest`.
//! Run by the `integration` step (`--ignored ignored-only`).
use super::super::PgOutcomeSink;
use crate::http::outcome::{OutcomeReport, OutcomeSink};
use crate::salt::tests::fixture::World;
use sqlx::Row as _;

#[tokio::test]
#[ignore = "needs METRILARK__CONTROL_DB__* (integration)"]
async fn parallel_first_flushes_cannot_exceed_sixteen_fresh_rows() {
    let world = World::new().await;
    let pool = world.login_pool("cp_ingest", 4).await;
    let empty = OutcomeReport::default();
    for number in 0..15 {
        PgOutcomeSink::new(pool.clone())
            .report(&format!("cap-{number}"), &empty)
            .await
            .expect("seed");
    }
    let left = PgOutcomeSink::new(pool.clone());
    let right = PgOutcomeSink::new(pool.clone());
    let (a, b) = tokio::join!(
        left.report("race-a", &empty),
        right.report("race-b", &empty)
    );
    let ok = matches!((&a, &b), (Ok(()), Err(_)) | (Err(_), Ok(())));
    assert!(ok, "exactly one first insert must win: {a:?} {b:?}");
    let fresh: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.ingest_outcome_flush WHERE flushed_at >= now() - interval '7 days'",
    )
    .fetch_one(&world.admin)
    .await
    .expect("count");
    assert_eq!(fresh, 16);
}

#[tokio::test]
#[ignore = "needs METRILARK__CONTROL_DB__* (integration)"]
async fn empty_report_refreshes_ingest_outcome_flush() {
    let world = World::new().await;
    let pool = world.login_pool("cp_ingest", 2).await;
    let sink = PgOutcomeSink::new(pool.clone());
    let instance = "outcome-live-1";

    sink.report(instance, &OutcomeReport::default())
        .await
        .expect("empty report");

    let flushed_at: chrono::DateTime<chrono::Utc> =
        sqlx::query("SELECT flushed_at FROM public.ingest_outcome_flush WHERE instance_id = $1")
            .bind(instance)
            .fetch_one(&world.admin)
            .await
            .expect("flush row")
            .try_get(0)
            .expect("flushed_at");
    assert!(flushed_at <= chrono::Utc::now());

    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    sink.report(instance, &OutcomeReport::default())
        .await
        .expect("second empty report");
    let again: chrono::DateTime<chrono::Utc> =
        sqlx::query("SELECT flushed_at FROM public.ingest_outcome_flush WHERE instance_id = $1")
            .bind(instance)
            .fetch_one(&world.admin)
            .await
            .expect("flush row")
            .try_get(0)
            .expect("flushed_at");
    assert!(again >= flushed_at);
}

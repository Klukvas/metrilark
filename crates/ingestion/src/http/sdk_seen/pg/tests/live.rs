//! Live `PgSdkSeenSink` against a migrated control-plane copy under `cp_ingest`.
//! Run by the `integration` step (`--ignored ignored-only`).
use super::super::PgSdkSeenSink;
use crate::http::sdk_seen::{SdkSeenReport, SdkSeenSink};
use crate::salt::tests::fixture::World;
use sqlx::Row as _;

#[tokio::test]
#[ignore = "needs METRILARK__CONTROL_DB__* (integration)"]
async fn empty_hourly_flush_updates_sdk_seen_flush() {
    let world = World::new().await;
    let pool = world.login_pool("cp_ingest", 2).await;
    let sink = PgSdkSeenSink::new(pool.clone());
    let instance = "sdk-seen-live-1";

    sink.report(instance, &SdkSeenReport::default())
        .await
        .expect("empty report");

    let flushed_at: chrono::DateTime<chrono::Utc> =
        sqlx::query("SELECT flushed_at FROM public.sdk_seen_flush WHERE instance_id = $1")
            .bind(instance)
            .fetch_one(&world.admin)
            .await
            .expect("flush row")
            .try_get(0)
            .expect("flushed_at");
    assert!(flushed_at <= chrono::Utc::now());

    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    sink.report(instance, &SdkSeenReport::default())
        .await
        .expect("second empty report");
    let again: chrono::DateTime<chrono::Utc> =
        sqlx::query("SELECT flushed_at FROM public.sdk_seen_flush WHERE instance_id = $1")
            .bind(instance)
            .fetch_one(&world.admin)
            .await
            .expect("flush row")
            .try_get(0)
            .expect("flushed_at");
    assert!(again >= flushed_at);
}

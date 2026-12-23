//! Narrow live checks for report_ch day facts / checkpoint / dim (3-04 S2–S4).
//! Registered via `scripts/ci.sh --only integration`.

use metrilark_core::config::Settings;
use metrilark_storage::clickhouse;
use metrilark_storage::report_ch::{load_agg_dim, load_day_facts, ping};
use uuid::Uuid;

#[tokio::test]
#[ignore = "needs compose ClickHouse; scripts/ci.sh --only integration"]
async fn query_templates_run_against_live_clickhouse() {
    let settings = Settings::load().expect("settings");
    let client = clickhouse::client_with_timeouts_named(
        &settings.clickhouse_query,
        "clickhouse_query",
        None,
    )
    .expect("query_ro client");
    ping(&client).await.expect("query_ro SELECT 1");

    let project = Uuid::nil();
    let environment = Uuid::nil();
    let day = chrono::NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
    let (facts, processed_until) = load_day_facts(
        &client,
        project,
        environment,
        1,
        day,
        day,
        &settings.processing.stream,
    )
    .await
    .expect("day facts query");
    assert!(facts.is_empty() || facts.contains_key(&day));
    // Watermark may be epoch when the stream has no rows yet.
    let _ = processed_until;

    let dim = load_agg_dim(&client, project, environment, 1, day, day, "path")
        .await
        .expect("agg_dim_daily template");
    assert!(dim.is_empty());
}

//! Live CH: ledger billable hourly = events_raw ∪ quarantine (3-03 S5).
//! Registered via `scripts/ci.sh --only integration`.
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    clippy::too_many_arguments
)]

use chrono::{Duration, TimeZone, Utc};
use metrilark_core::config::{ClickHouseSettings, Settings};
use metrilark_metering::{
    AlertCooldownGate, ExclusionSpan, HourCount, ReconcileExclusion, reconcile_with_clickhouse,
};
use metrilark_storage::clickhouse::{self, AnalyticsHttp};
use metrilark_storage::reconcile_ch::fetch_billable_hourly;
use secrecy::SecretString;
use uuid::Uuid;

fn ch_settings(user: &str, password_env: &[&str]) -> ClickHouseSettings {
    let base = Settings::load().expect("settings").clickhouse;
    let password = password_env
        .iter()
        .find_map(|name| std::env::var(name).ok())
        .unwrap_or_else(|| panic!("missing password for {user}"));
    ClickHouseSettings {
        url: base.url,
        user: user.into(),
        database: base.database,
        password: Some(SecretString::from(password)),
        password_file: None,
    }
}

fn worker_client() -> AnalyticsHttp {
    clickhouse::client(&ch_settings(
        "worker",
        &[
            "METRILARK_DEV_CLICKHOUSE_WORKER_PASSWORD",
            "METRILARK__CLICKHOUSE__PASSWORD",
        ],
    ))
    .expect("worker client")
}

async fn insert_quarantine(
    worker: &AnalyticsHttp,
    org: Uuid,
    project: Uuid,
    environment: Uuid,
    event_id: &str,
    accepted_at: &str,
    day: &str,
    env_kind: &str,
) {
    let empty = "";
    worker
        .query(
            "INSERT INTO quarantine \
             (organization_id, project_id, environment_id, generation, source_class, event_id, \
              accepted_at, analytic_date, journal_epoch, journal_txid, journal_seq, ver, mapping_v, \
              error_code, bill_class, field_path, payload, env_kind) \
             VALUES \
             ({org:UUID}, {project:UUID}, {environment:UUID}, {generation:UInt64}, {source_class:String}, \
              {event_id:String}, toDateTime64({accepted_at:String}, 6, {tz:String}), toDate({day:String}), \
              1, 1, 1, 1, 1, {error_code:String}, {bill_class:String}, {empty:String}, {empty:String}, \
              {env_kind:String})",
        )
        .param("org", org)
        .param("project", project)
        .param("environment", environment)
        .param("generation", 1_u64)
        .param("source_class", "public_browser")
        .param("event_id", event_id)
        .param("accepted_at", accepted_at)
        .param("tz", "UTC")
        .param("day", day)
        .param("error_code", "mapping_error")
        .param("bill_class", "billable")
        .param("empty", empty)
        .param("env_kind", env_kind)
        .execute()
        .await
        .expect("quarantine seed");
}

async fn insert_raw(
    worker: &AnalyticsHttp,
    org: Uuid,
    project: Uuid,
    environment: Uuid,
    event_id: &str,
    accepted_at: &str,
    day: &str,
) {
    // Partial column list: ClickHouse fills the rest with type defaults.
    worker
        .query(
            "INSERT INTO events_raw \
             (organization_id, project_id, environment_id, generation, source_class, event_id, \
              accepted_at, analytic_date, project_tz, batch_index, journal_txid, journal_seq, ver, \
              mapping_v, schema_version, cleaner_version, config_version, name, occurred_at, t_raw, \
              late, clock_skew, host, path, has_business_key, bill_class) \
             VALUES \
             ({org:UUID}, {project:UUID}, {environment:UUID}, {generation:UInt64}, {source_class:String}, \
              {event_id:String}, toDateTime64({accepted_at:String}, 6, {tz:String}), toDate({day:String}), \
              {tz_name:String}, 0, 1, 1, 1, 1, 1, 1, 1, {name:String}, \
              toDateTime64({accepted_at:String}, 3, {tz:String}), toDateTime64({accepted_at:String}, 6, {tz:String}), \
              0, 0, {host:String}, {path:String}, 0, {bill_class:String})",
        )
        .param("org", org)
        .param("project", project)
        .param("environment", environment)
        .param("generation", 1_u64)
        .param("source_class", "public_browser")
        .param("event_id", event_id)
        .param("accepted_at", accepted_at)
        .param("tz", "UTC")
        .param("day", day)
        .param("tz_name", "UTC")
        .param("name", "pageview")
        .param("host", "example.test")
        .param("path", "/")
        .param("bill_class", "billable")
        .execute()
        .await
        .expect("events_raw seed");
}

#[tokio::test]
#[ignore = "needs compose ClickHouse; scripts/ci.sh --only integration"]
async fn ledger_billable_hourly_counts_raw_and_quarantine() {
    let _ = std::env::var("METRILARK__CLICKHOUSE__URL").expect("METRILARK__CLICKHOUSE__URL");
    let settings = Settings::load().expect("settings");
    metrilark_storage::clickhouse_migrations::migrate_clickhouse(&settings.clickhouse)
        .await
        .expect("migrate-clickhouse");

    let org = Uuid::new_v4();
    let project = Uuid::new_v4();
    let production_env = Uuid::new_v4();
    let staging_env = Uuid::new_v4();
    let hour = Utc.with_ymd_and_hms(2033, 7, 1, 10, 0, 0).unwrap();
    let accepted_at = hour.format("%Y-%m-%d %H:%M:%S%.6f").to_string();
    let day = hour.date_naive().to_string();
    let worker = worker_client();
    let production_envs = [production_env];

    // Two quarantine billable/production rows for the sealed hour.
    for event_id in ["recon-q1", "recon-q2"] {
        insert_quarantine(
            &worker,
            org,
            project,
            production_env,
            event_id,
            accepted_at.as_str(),
            day.as_str(),
            "production",
        )
        .await;
    }

    let rows = fetch_billable_hourly(
        &worker,
        org,
        hour,
        hour + Duration::hours(1),
        &production_envs,
    )
    .await
    .expect("fetch_billable_hourly");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].organization_id, org);
    assert_eq!(rows[0].project_id, Some(project));
    assert_eq!(rows[0].hour_utc, hour);
    assert_eq!(rows[0].units, 2);

    // Staging billable raw + quarantine must not move the CH side.
    insert_raw(
        &worker,
        org,
        project,
        staging_env,
        "recon-stg-raw",
        accepted_at.as_str(),
        day.as_str(),
    )
    .await;
    insert_quarantine(
        &worker,
        org,
        project,
        staging_env,
        "recon-stg-q",
        accepted_at.as_str(),
        day.as_str(),
        "staging",
    )
    .await;
    let after_staging = fetch_billable_hourly(
        &worker,
        org,
        hour,
        hour + Duration::hours(1),
        &production_envs,
    )
    .await
    .expect("fetch after staging");
    assert_eq!(after_staging.len(), 1, "{after_staging:?}");
    assert_eq!(after_staging[0].units, 2, "staging must not count");

    // Production raw with an id from the production env list still counts.
    insert_raw(
        &worker,
        org,
        project,
        production_env,
        "recon-prod-raw",
        accepted_at.as_str(),
        day.as_str(),
    )
    .await;
    let after_prod = fetch_billable_hourly(
        &worker,
        org,
        hour,
        hour + Duration::hours(1),
        &production_envs,
    )
    .await
    .expect("fetch after production raw");
    assert_eq!(after_prod.len(), 1, "{after_prod:?}");
    assert_eq!(after_prod[0].units, 3);

    let ledger = [HourCount {
        hour_utc: hour,
        organization_id: org,
        project_id: Some(project),
        units: 3,
    }];
    let mut gate = AlertCooldownGate::coverage_reconcile();
    let breaches = reconcile_with_clickhouse(&ledger, &after_prod, &[], hour, &mut gate);
    assert!(breaches.is_empty(), "{breaches:?}");

    let mismatch_ledger = [HourCount {
        hour_utc: hour,
        organization_id: org,
        project_id: Some(project),
        units: 5_000,
    }];
    let breaches = reconcile_with_clickhouse(&mismatch_ledger, &after_prod, &[], hour, &mut gate);
    assert!(!breaches.is_empty());

    // restore_gap exclusion skips the CH-side mismatch.
    let exclusions = [ExclusionSpan {
        organization_id: Some(org),
        project_id: Some(project),
        from: hour,
        to: hour,
        reason: ReconcileExclusion::RestoreGapVersusClickhouse,
    }];
    let muted = reconcile_with_clickhouse(
        &mismatch_ledger,
        &after_prod,
        &exclusions,
        hour + Duration::hours(1),
        &mut gate,
    );
    assert!(muted.is_empty(), "{muted:?}");
}

//! Live CH: generation filter on diag_daily / diag_purge / quarantine (3-06 S5 M1).
//! Registered via `scripts/ci.sh --only integration`.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use chrono::{NaiveDate, TimeZone, Utc};
use metrilark_core::config::{ClickHouseSettings, Settings};
use metrilark_storage::clickhouse::{self, AnalyticsHttp};
use metrilark_storage::diagnostics_ch::{DiagnosticsChScope, load_diagnostics_counters};
use secrecy::SecretString;
use uuid::Uuid;

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("missing {name}"))
}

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

fn builder_client() -> AnalyticsHttp {
    clickhouse::client(&ch_settings(
        "builder",
        &[
            "METRILARK__CLICKHOUSE_BUILDER__PASSWORD",
            "METRILARK_DEV_CLICKHOUSE_BUILDER_PASSWORD",
        ],
    ))
    .expect("builder client")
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

fn maint_client() -> AnalyticsHttp {
    clickhouse::client(&ch_settings(
        "maint",
        &[
            "METRILARK_DEV_CLICKHOUSE_MAINT_PASSWORD",
            "METRILARK__CLICKHOUSE_MAINT__PASSWORD",
        ],
    ))
    .expect("maint client")
}

#[tokio::test]
#[ignore = "needs compose ClickHouse; scripts/ci.sh --only integration"]
async fn diagnostics_counters_ignore_other_generation() {
    let _ = env("METRILARK__CLICKHOUSE__URL");
    let settings = Settings::load().expect("settings");
    metrilark_storage::clickhouse_migrations::migrate_clickhouse(&settings.clickhouse)
        .await
        .expect("migrate-clickhouse");

    // Fresh ids each run so repeated integration passes do not accumulate MergeTree rows.
    let org = Uuid::new_v4();
    let project = Uuid::new_v4();
    let environment = Uuid::new_v4();
    let day = NaiveDate::from_ymd_opt(2032, 6, 15).unwrap();
    let day_s = day.to_string();
    let since = Utc.with_ymd_and_hms(2032, 6, 14, 0, 0, 0).unwrap();
    let empty = "";
    let bot_kind = "bot_events";
    let rule_kind = "redaction_rule";
    let rule_key = "email_in_url";
    let purge_kind = "quarantine_purged";
    let source_class = "public_browser";
    let accepted_at = "2032-06-15 12:00:00";
    let tz = "UTC";
    let error_code = "invalid_payload";
    let bill_class = "billable";

    let builder = builder_client();
    // Stale generation 1 must not appear in live counters for generation 2.
    for (generation, bots, privacy) in [(1_u64, 900_u64, 700_u64), (2_u64, 3_u64, 4_u64)] {
        builder
            .query(
                "INSERT INTO diag_daily \
                 (organization_id, project_id, environment_id, generation, analytic_date, kind, key, value) \
                 VALUES \
                 ({org:UUID}, {project:UUID}, {environment:UUID}, {generation:UInt64}, toDate({day:String}), \
                  {bot_kind:String}, {empty:String}, {bots:UInt64}), \
                 ({org:UUID}, {project:UUID}, {environment:UUID}, {generation:UInt64}, toDate({day:String}), \
                  {rule_kind:String}, {rule_key:String}, {privacy:UInt64})",
            )
            .param("org", org)
            .param("project", project)
            .param("environment", environment)
            .param("generation", generation)
            .param("day", day_s.as_str())
            .param("bot_kind", bot_kind)
            .param("empty", empty)
            .param("bots", bots)
            .param("rule_kind", rule_kind)
            .param("rule_key", rule_key)
            .param("privacy", privacy)
            .execute()
            .await
            .expect("diag_daily seed");
    }

    let maint = maint_client();
    for (generation, purged) in [(1_u64, 500_u64), (2_u64, 7_u64)] {
        maint
            .query(
                "INSERT INTO diag_purge \
                 (organization_id, project_id, environment_id, generation, analytic_date, kind, value, at) \
                 VALUES \
                 ({org:UUID}, {project:UUID}, {environment:UUID}, {generation:UInt64}, toDate({day:String}), \
                  {purge_kind:String}, {purged:UInt64}, now())",
            )
            .param("org", org)
            .param("project", project)
            .param("environment", environment)
            .param("generation", generation)
            .param("day", day_s.as_str())
            .param("purge_kind", purge_kind)
            .param("purged", purged)
            .execute()
            .await
            .expect("diag_purge seed");
    }

    let worker = worker_client();
    for (generation, event_id) in [(1_u64, "stale-gen1"), (2_u64, "live-gen2")] {
        worker
            .query(
                "INSERT INTO quarantine \
                 (organization_id, project_id, environment_id, generation, source_class, event_id, \
                  accepted_at, analytic_date, journal_epoch, journal_txid, journal_seq, ver, mapping_v, \
                  error_code, bill_class, field_path, payload) \
                 VALUES \
                 ({org:UUID}, {project:UUID}, {environment:UUID}, {generation:UInt64}, {source_class:String}, \
                  {event_id:String}, toDateTime64({accepted_at:String}, 6, {tz:String}), toDate({day:String}), \
                  1, 1, 1, 1, 1, {error_code:String}, {bill_class:String}, {empty:String}, {empty:String})",
            )
            .param("org", org)
            .param("project", project)
            .param("environment", environment)
            .param("generation", generation)
            .param("source_class", source_class)
            .param("event_id", event_id)
            .param("accepted_at", accepted_at)
            .param("tz", tz)
            .param("day", day_s.as_str())
            .param("error_code", error_code)
            .param("bill_class", bill_class)
            .param("empty", empty)
            .execute()
            .await
            .expect("quarantine seed");
    }

    let reader = clickhouse::client_with_timeouts_named(
        &settings.clickhouse_query,
        "clickhouse_query",
        None,
    )
    .expect("query_ro");
    let counters = load_diagnostics_counters(
        &reader,
        DiagnosticsChScope {
            project,
            environment,
            generation: 2,
            from: day,
            to: day,
            since,
            stream: &settings.processing.stream,
        },
    )
    .await
    .expect("load counters");

    assert_eq!(counters.bots, 3, "stale generation bots must stay out");
    assert_eq!(
        counters.privacy_redactions.get("email_in_url"),
        Some(&4),
        "stale generation privacy must stay out"
    );
    assert_eq!(
        counters.quarantined,
        8, // live quarantine row (1) + purge (7)
        "stale generation quarantine/purge must stay out"
    );
}

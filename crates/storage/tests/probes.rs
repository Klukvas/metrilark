//! Probes against real endpoints.
//!
//! The `#[ignore]` tests need the compose services and their settings in the
//! environment: `scripts/ci.sh --only integration` provides both, or by hand
//! `docker compose -f docker-compose.dev.yml up -d`, `set -a; source .env` and
//! `cargo nextest run --run-ignored ignored-only`.

use std::collections::HashMap;
use std::time::Duration;

use metrilark_core::config::{EnvSource, Settings};
use metrilark_core::health::Probe;
use metrilark_storage::clickhouse::{self, ClickHouseProbe};
use metrilark_storage::postgres::{self, PostgresProbe};

fn settings(pairs: &[(&str, &str)]) -> Settings {
    let map: HashMap<String, String> = pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect();
    Settings::load_from(EnvSource::Map(map)).expect("valid settings")
}

/// Uses the developer's real environment (`.env` sourced into the shell).
fn live_settings() -> Settings {
    Settings::load().expect("valid settings from the environment")
}

#[tokio::test]
async fn postgres_probe_fails_fast_when_nothing_listens() {
    // Port 1 is privileged and unused on developer machines and CI runners.
    let settings = settings(&[
        ("METRILARK__CONTROL_DB__PORT", "1"),
        ("METRILARK__CONTROL_DB__PASSWORD", "unused"),
        ("METRILARK__CONTROL_DB__ACQUIRE_TIMEOUT_MS", "500"),
    ]);
    let pool = postgres::lazy_pool(&settings.control_db, "control_db").expect("pool");
    let probe = PostgresProbe::new("control_db", pool);
    let outcome = tokio::time::timeout(Duration::from_secs(5), probe.check())
        .await
        .expect("probe respects acquire_timeout_ms");
    assert!(outcome.is_err());
}

#[tokio::test]
async fn clickhouse_probe_fails_when_nothing_listens() {
    let settings = settings(&[
        ("METRILARK__CLICKHOUSE__URL", "http://127.0.0.1:1"),
        ("METRILARK__CLICKHOUSE__PASSWORD", "unused"),
    ]);
    let probe = ClickHouseProbe::new(clickhouse::client(&settings.clickhouse).expect("client"));
    let outcome = tokio::time::timeout(Duration::from_secs(5), probe.check())
        .await
        .expect("refused connection returns quickly");
    assert!(outcome.is_err());
}

#[tokio::test]
#[ignore = "needs the compose services; scripts/ci.sh --only integration"]
async fn live_control_and_journal_databases_answer() {
    let settings = live_settings();
    for (name, section) in [
        ("control_db", &settings.control_db),
        ("journal_db", &settings.journal_db),
    ] {
        let pool = postgres::lazy_pool(section, name).expect("pool");
        PostgresProbe::new(name, pool)
            .check()
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"));
    }
}

#[tokio::test]
#[ignore = "needs the compose services; scripts/ci.sh --only integration"]
async fn live_clickhouse_answers() {
    let settings = live_settings();
    let client = clickhouse::client(&settings.clickhouse).expect("client");
    ClickHouseProbe::new(client)
        .check()
        .await
        .expect("clickhouse answers SELECT 1");
}

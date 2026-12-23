//! HTTP integration seam of the `ingest` binary: the router it mounts on
//! `PgControl` and `PgJournalWriter` (see `main.rs`).
pub use metrilark_ingestion::http::{HttpConfig, ingest_router, ingest_router_with_config};
/// The path of the mounted route, as published at startup.
pub const INGEST_ROUTE: &str = metrilark_ingestion::http::EVENTS_PATH;

/// Public route templates published by the binary.
pub const ROUTES: [&str; 1] = [INGEST_ROUTE];

pub mod control_readiness;
pub mod startup;

#[cfg(test)]
mod config_tests {
    use metrilark_core::config::{EnvSource, Settings};
    use std::collections::HashMap;
    #[test]
    fn documented_journal_overrides_load_the_sampler_and_both_maintenance_nodes() {
        let example = include_str!("../../../.env.example");
        let block = example
            .split_once("# BEGIN JOURNAL ADDRESS OVERRIDES\n")
            .expect("combined override example")
            .1
            .split_once("# END JOURNAL ADDRESS OVERRIDES")
            .expect("end example")
            .0;
        let overrides = block
            .lines()
            .filter_map(|line| line.strip_prefix("# "))
            .filter_map(|line| line.split_once('='))
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect::<HashMap<_, _>>();
        let settings = Settings::load_from(EnvSource::Map(overrides)).expect("documented settings");
        assert_eq!(settings.journal_db.port, 5543);
        assert_eq!(settings.journal_db.database, "journal_override");
        for database in [&settings.journal_sampler_db, &settings.journal_maint_db] {
            assert_eq!(database.port, settings.journal_db.port);
            assert_eq!(database.database, settings.journal_db.database);
        }
        assert_eq!(settings.journal_maint_standby_db.port, 5544);
        assert_eq!(
            settings.journal_maint_standby_db.database,
            settings.journal_db.database
        );
        assert_eq!(settings.journal_sampler_db.user, "budget_sampler");
        assert_eq!(settings.journal_maint_db.user, "journal_maint");
    }
}

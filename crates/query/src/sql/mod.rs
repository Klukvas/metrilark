//! Static ClickHouse templates with `{name:Type}` parameters only.
//!
//! Templates live next to this module as `*.ch.sql` so `ch-templates` CI lints
//! them. Callers pass values via `.param(...)`, never client-side bind.

/// Scope predicate shared by report SELECTs (project, env, generation).
pub const SCOPE_PREDICATE: &str = concat!(
    "project_id = {project:UUID} ",
    "AND environment_id = {environment:UUID} ",
    "AND generation = {generation:UInt64}"
);

pub const DAY_MARKERS: &str = include_str!("day_markers.ch.sql");
pub const DIRTY_CURSORS: &str = include_str!("dirty_cursors.ch.sql");
pub const CHECKPOINT: &str = include_str!("checkpoint.ch.sql");
pub const RAW_PROBE: &str = include_str!("raw_probe.ch.sql");
pub const AGG_DAY: &str = include_str!("agg_day.ch.sql");
pub const AGG_15M: &str = include_str!("agg_15m.ch.sql");
pub const AGG_DIM_DAILY: &str = include_str!("agg_dim_daily.ch.sql");
pub const AGG_DIM_GOALS: &str = include_str!("agg_dim_goals.ch.sql");
pub const RAW_DAY: &str = include_str!("raw_day.ch.sql");
/// Narrow raw projection for funnels (same scope / FINAL as `RAW_DAY`).
pub const FUNNEL_DAY: &str = include_str!("funnel_day.ch.sql");
/// Goal cells of a foreign-timezone report: raw events of the actual
/// interval grouped by the report's local date of `accepted_at`.
pub const GOAL_REPORT_TZ: &str = include_str!("goal_report_tz.ch.sql");
/// The same reads of a staging environment: its rows (and diagnostics) live
/// in `events_raw_staging` (ADR-0006), and a table name is not a parameter.
pub const RAW_DAY_STAGING: &str = include_str!("raw_day_staging.ch.sql");
pub const FUNNEL_DAY_STAGING: &str = include_str!("funnel_day_staging.ch.sql");
pub const GOAL_REPORT_TZ_STAGING: &str = include_str!("goal_report_tz_staging.ch.sql");
pub const DIAG_DAILY: &str = include_str!("diag_daily.ch.sql");
pub const DIAG_PURGE: &str = include_str!("diag_purge.ch.sql");
pub const QUARANTINE_COUNT: &str = include_str!("quarantine_count.ch.sql");
pub const PING: &str = include_str!("ping.ch.sql");
/// The staging raw floor (4-07 S20): TTL drops of `events_raw_staging` in
/// `system.part_log` (only the columns `query_ro` and `maint` may read) and
/// the floors `maint` kept in `staging_raw_floor`. Not scoped to a project:
/// TTL drops whole days for every staging environment at once.
pub const STAGING_FLOOR_DROPS: &str = include_str!("staging_floor_drops.ch.sql");
pub const STAGING_FLOOR_KEPT: &str = include_str!("staging_floor_kept.ch.sql");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_use_typed_params_and_scope() {
        assert_eq!(PING.trim(), "SELECT 1");
        for sql in [
            DAY_MARKERS,
            DIRTY_CURSORS,
            RAW_PROBE,
            AGG_DAY,
            AGG_15M,
            AGG_DIM_DAILY,
            AGG_DIM_GOALS,
            RAW_DAY,
            FUNNEL_DAY,
            GOAL_REPORT_TZ,
            DIAG_DAILY,
            DIAG_PURGE,
            QUARANTINE_COUNT,
        ] {
            assert!(sql.contains("{project:UUID}"));
            assert!(sql.contains("{environment:UUID}"));
            assert!(!sql.contains('?'));
        }
        for sql in [
            DAY_MARKERS,
            RAW_PROBE,
            AGG_DAY,
            AGG_15M,
            AGG_DIM_DAILY,
            AGG_DIM_GOALS,
            RAW_DAY,
            FUNNEL_DAY,
            GOAL_REPORT_TZ,
            DIAG_DAILY,
            DIAG_PURGE,
            QUARANTINE_COUNT,
        ] {
            assert!(sql.contains("{generation:UInt64}"));
        }
        assert!(AGG_DIM_DAILY.contains("{dimension:String}"));
        assert!(AGG_DIM_GOALS.contains("{dimension:String}"));
        assert!(AGG_DIM_GOALS.contains("source_class"));
        // dirty_days has no generation column (ADR-0006 schema).
        assert!(!DIRTY_CURSORS.contains("generation"));
        assert!(CHECKPOINT.contains("{stream:String}"));
        assert!(RAW_PROBE.contains("FINAL"));
        assert!(RAW_DAY.contains("FINAL"));
        assert!(RAW_PROBE.contains("do_not_merge_across_partitions_select_final"));
        assert!(RAW_DAY.contains("do_not_merge_across_partitions_select_final"));
        assert_eq!(
            FUNNEL_DAY.split("FROM").nth(1),
            RAW_DAY.split("FROM").nth(1),
            "funnel reads the same scope, FINAL and settings as raw_day"
        );
        assert!(!FUNNEL_DAY.contains("properties"));
        assert!(GOAL_REPORT_TZ.contains("FROM events_raw FINAL"));
        assert!(GOAL_REPORT_TZ.contains("{report_tz:String}"));
        assert!(GOAL_REPORT_TZ.contains("do_not_merge_across_partitions_select_final = 1"));
        assert!(GOAL_REPORT_TZ.contains("optimize_move_to_prewhere_if_final = 1"));
        assert!(!GOAL_REPORT_TZ.contains("properties"));
    }

    #[test]
    fn staging_templates_differ_only_in_the_raw_table() {
        for (production, staging) in [
            (RAW_DAY, RAW_DAY_STAGING),
            (FUNNEL_DAY, FUNNEL_DAY_STAGING),
            (GOAL_REPORT_TZ, GOAL_REPORT_TZ_STAGING),
        ] {
            assert_eq!(production.matches("FROM events_raw FINAL").count(), 1);
            assert_eq!(
                production.replace("FROM events_raw FINAL", "FROM events_raw_staging FINAL"),
                staging
            );
        }
    }

    #[test]
    fn staging_floor_reads_only_the_granted_part_log_columns() {
        // users.xml grants query_ro and maint SELECT(database, table,
        // event_type, merge_reason, partition_id, event_time) only.
        let granted = [
            "database",
            "table",
            "event_type",
            "merge_reason",
            "partition_id",
            "event_time",
        ];
        let body = STAGING_FLOOR_DROPS.replace(['(', ')', ',', '\n'], " ");
        for word in body.split_whitespace() {
            let is_column = word.chars().all(|c| c.is_ascii_lowercase() || c == '_')
                && !["select", "from", "where", "and", "in", "as"].contains(&word);
            if is_column && word != "observed_at" {
                assert!(
                    granted.contains(&word),
                    "part_log column {word} is not granted"
                );
            }
        }
        for param in [
            "{table:String}",
            "{event_type:String}",
            "{reasons:Array(String)}",
        ] {
            assert!(STAGING_FLOOR_DROPS.contains(param));
        }
        assert!(STAGING_FLOOR_DROPS.contains("database = currentDatabase()"));
        assert!(STAGING_FLOOR_KEPT.contains("FROM staging_raw_floor"));
        // An alias equal to a column shadows it in the other aggregates.
        for column in ["floor_date", "observed_at", "unknown_since"] {
            assert!(!STAGING_FLOOR_KEPT.contains(&format!("AS {column}")));
        }
        for sql in [STAGING_FLOOR_DROPS, STAGING_FLOOR_KEPT] {
            assert!(!sql.contains('\''));
            assert!(!sql.contains('?'));
        }
    }

    #[test]
    fn scope_predicate_is_parameter_only() {
        assert!(SCOPE_PREDICATE.contains("{project:UUID}"));
        assert!(!SCOPE_PREDICATE.contains('\''));
    }
}

//! ADR-0008 §15. The dedicated project sends exactly one diagnostic
//! event per UTC minute. Use the configured start, never min(occurred_at):
//! missing first and last hours must be visible after a restore.
use super::Outcome;
use chrono::{DateTime, Utc};
use clickhouse::Client;
use serde_json::json;
use uuid::Uuid;

const SQL: &str = include_str!("canary.ch.sql");
const HOUR: i64 = 3600;
// The staging table drops calendar days after seven days. Stay clear
// of the oldest partially expired day. The probe project runs in UTC.
const KEEP_HOURS: i64 = 6 * 24;
// What the probe sends (ops/restore-canary.mjs); the template takes them as
// parameters so no literal sits in the query text.
const BILL_CLASS: &str = "diagnostic";
const SOURCE_CLASS: &str = "trusted_server";
const EVENT_NAME: &str = "restore_canary";
/// Followed by the event's whole minute index since the Unix epoch.
const EVENT_ID_PREFIX: &str = "mlk_restore_";

#[derive(Debug, Clone, Copy)]
pub struct Canary {
    pub project: Uuid,
    pub environment: Uuid,
    /// First minute for which the probe was scheduled.
    pub started_at: DateTime<Utc>,
}

#[derive(clickhouse::Row, serde::Deserialize, Debug, Clone)]
pub(crate) struct Hour {
    pub hour_index: i64,
    pub total: u64,
    pub minutes_seen: u64,
    pub matching: u64,
}

fn window(probe: Canary, restore: DateTime<Utc>) -> Option<(i64, i64)> {
    if probe.project.is_nil()
        || probe.environment.is_nil()
        || probe.started_at.timestamp() < 0
        || probe.started_at.timestamp() % 60 != 0
        || probe.started_at.timestamp_subsec_nanos() != 0
    {
        return None;
    }
    let end = restore.timestamp().div_euclid(HOUR);
    let first = (probe.started_at.timestamp() + HOUR - 1) / HOUR;
    let start = first.max(end - KEEP_HOURS);
    (start < end).then_some((start, end))
}

pub(crate) fn compare(start: i64, end: i64, hours: &[Hour]) -> Outcome {
    if start >= end {
        return Outcome::Unavailable {
            code: "canary_no_complete_hours",
        };
    }
    let mut details =
        json!({"start_hour":start,"end_hour_exclusive":end,"hours_read": hours.len()});
    for (index, expected) in (start..end).enumerate() {
        let row = hours.get(index).filter(|r| r.hour_index == expected);
        if !row.is_some_and(|r| r.total == 60 && r.minutes_seen == 60 && r.matching == 60) {
            details["first_bad_hour"] = json!(expected);
            details["events"] = json!(row.map_or(0, |r| r.total));
            details["minutes_seen"] = json!(row.map_or(0, |r| r.minutes_seen));
            details["matching"] = json!(row.map_or(0, |r| r.matching));
            return Outcome::Failed {
                code: "canary_mismatch",
                details,
            };
        }
    }
    if i64::try_from(hours.len()) != Ok(end - start) {
        return Outcome::Failed {
            code: "canary_mismatch",
            details,
        };
    }
    Outcome::Passed(details)
}

pub async fn run_canary(builder: &Client, probe: Canary, restore: DateTime<Utc>) -> Outcome {
    let Some((start, end)) = window(probe, restore) else {
        return Outcome::Unavailable {
            code: "canary_window_invalid",
        };
    };
    let rows = builder
        .query(SQL)
        .param("project", probe.project)
        .param("environment", probe.environment)
        .param("start_ms", start * HOUR * 1000)
        .param("end_ms", end * HOUR * 1000)
        .param("bill_class", BILL_CLASS)
        .param("source_class", SOURCE_CLASS)
        .param("name", EVENT_NAME)
        .param("event_id_prefix", EVENT_ID_PREFIX)
        .fetch_all::<Hour>()
        .await;
    match rows {
        Ok(hours) => compare(start, end, &hours),
        Err(_) => Outcome::Unavailable {
            code: "canary_read_failed",
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn canary_uses_only_complete_hours_and_never_uses_empty_evidence() {
        let start = DateTime::from_timestamp(600, 0).unwrap();
        let probe = Canary {
            project: Uuid::new_v4(),
            environment: Uuid::new_v4(),
            started_at: start,
        };
        let at = |hour| DateTime::from_timestamp(hour * HOUR + 30, 0).unwrap();
        assert_eq!(window(probe, at(1)), None);
        assert_eq!(window(probe, at(3)), Some((1, 3)));
        assert_eq!(window(probe, at(160)), Some((16, 160)));
        assert_eq!(
            window(
                Canary {
                    environment: Uuid::nil(),
                    ..probe
                },
                at(3)
            ),
            None
        );
        assert!(!compare(1, 1, &[]).passed());
        assert!(!compare(1, 2, &[]).passed());
    }

    #[test]
    fn template_takes_every_probe_value_as_a_bound_parameter() {
        assert!(!SQL.contains('\''), "a literal would bypass the parameters");
        for (name, kind) in [
            ("project", "UUID"),
            ("environment", "UUID"),
            ("start_ms", "Int64"),
            ("end_ms", "Int64"),
            ("bill_class", "String"),
            ("source_class", "String"),
            ("name", "String"),
            ("event_id_prefix", "String"),
        ] {
            assert!(SQL.contains(&format!("{{{name}:{kind}}}")), "{name}");
        }
    }

    #[test]
    fn canary_rejects_gaps_duplicates_and_other_events_at_the_same_total() {
        let row = Hour {
            hour_index: 1,
            total: 60,
            minutes_seen: 60,
            matching: 60,
        };
        assert!(compare(1, 2, std::slice::from_ref(&row)).passed());
        assert!(!compare(1, 3, std::slice::from_ref(&row)).passed());
        assert!(!compare(0, 2, std::slice::from_ref(&row)).passed());
        for bad in [
            Hour { total: 61, ..row },
            Hour {
                minutes_seen: 59,
                ..row
            },
            Hour {
                matching: 59,
                ..row
            },
        ] {
            assert!(!compare(1, 2, &[bad]).passed());
        }
    }
}

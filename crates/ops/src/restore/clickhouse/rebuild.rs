//! Steps 7, 8 and 11 (ADR-0006 §10), after replay caught the watermark up:
//! rebuild the days closed in the 48 h before the copy's cut (the copy's
//! `agg_day` marker may be ahead of the other aggregate tables, FREEZE order
//! is not guaranteed), `OPTIMIZE … FINAL` their raw partitions — only for
//! read speed — and compare `agg_day` of the rebuilt days with a recompute
//! from raw.
//!
//! The rebuild runs through `DayBuilder::rebuild_during_restore` (builder
//! user, its own leader lock per day, the restore's own pause rows not
//! honoured); the caller runs it outside any leader turn (4-06 S17 binding),
//! with the worker stopped. A day the builder left undone is an error, never
//! a quiet pass.
use super::ChRestoreError;
use chrono::{DateTime, Duration, NaiveDate, Utc};
use clickhouse::Client;
use metrilark_processing::LeaderError;
use metrilark_processing::builder::{
    AggDaySnapshot, BuilderCounts, BuilderError, DayBuilder, ProjectDay, VerifyOutcome,
    compare_day, recompute_agg_day_snapshot,
};
use metrilark_processing::registry::RegistrySnapshot;
use std::collections::BTreeSet;
use uuid::Uuid;

const CLOSED_DAYS: &str = include_str!("closed_days.ch.sql");
const OPTIMIZE_RAW: &str = include_str!("optimize_raw.ch.sql");
const STORED_AGG_DAY: &str = include_str!("stored_agg_day.ch.sql");

/// How far before the cut a closed day is not trusted.
pub const CLOSED_WINDOW: Duration = Duration::hours(48);

#[derive(clickhouse::Row, serde::Deserialize)]
struct ClosedDay {
    #[serde(with = "clickhouse::serde::uuid")]
    project_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    environment_id: Uuid,
    #[serde(with = "clickhouse::serde::chrono::date")]
    analytic_date: NaiveDate,
}

/// Days whose `agg_day` marker was built in `(cut − 48 h, cut]`.
pub async fn closed_before_cut(
    client: &Client,
    cut: DateTime<Utc>,
) -> Result<Vec<ProjectDay>, ChRestoreError> {
    let rows = client
        .query(CLOSED_DAYS)
        .param("from", (cut - CLOSED_WINDOW).timestamp())
        .param("to", cut.timestamp())
        .fetch_all::<ClosedDay>()
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| ProjectDay {
            project_id: row.project_id,
            environment_id: row.environment_id,
            analytic_date: row.analytic_date,
        })
        .collect())
}

/// The days to rebuild: closed before the cut, plus the registry pass's
/// key days; each once, in order.
pub fn rebuild_set(closed: &[ProjectDay], keys: &[ProjectDay]) -> Vec<ProjectDay> {
    let ordered: BTreeSet<(Uuid, Uuid, NaiveDate)> = closed
        .iter()
        .chain(keys)
        .map(|day| (day.project_id, day.environment_id, day.analytic_date))
        .collect();
    ordered
        .into_iter()
        .map(|(project_id, environment_id, analytic_date)| ProjectDay {
            project_id,
            environment_id,
            analytic_date,
        })
        .collect()
}

pub async fn rebuild_days(builder: &DayBuilder, days: &[ProjectDay]) -> Result<(), ChRestoreError> {
    if days.is_empty() {
        return Ok(());
    }
    let now = builder.server_now().await?;
    let counts = match builder.rebuild_during_restore(days, now).await {
        Ok(counts) => counts,
        Err(BuilderError::Leader(LeaderError::Contended)) => return Err(worker_running()),
        Err(other) => return Err(other.into()),
    };
    rebuilt(&counts)
}

fn worker_running() -> ChRestoreError {
    ChRestoreError::Refused("restore_worker_running")
}

/// Every listed day was built or had nothing to build: a day left for a
/// later run (the leader key held elsewhere, the per-run cap) is not done.
fn rebuilt(counts: &BuilderCounts) -> Result<(), ChRestoreError> {
    if counts.leader_contended {
        return Err(worker_running());
    }
    if counts.paused || counts.days_deferred > 0 {
        return Err(ChRestoreError::Refused("rebuild_incomplete"));
    }
    Ok(())
}

/// `OPTIMIZE … FINAL` of each touched raw partition, once per date.
pub async fn optimize_raw(client: &Client, days: &[ProjectDay]) -> Result<(), ChRestoreError> {
    let dates: BTreeSet<NaiveDate> = days.iter().map(|day| day.analytic_date).collect();
    for day in dates {
        client
            .query(OPTIMIZE_RAW)
            .param("day", day)
            .execute()
            .await?;
    }
    Ok(())
}

#[derive(clickhouse::Row, serde::Deserialize)]
struct Stored {
    metrics_v: u16,
    visitors: u64,
    visits: u64,
    pageviews: u64,
    events: u64,
    server_events: u64,
}

/// Step 11: stored `agg_day` against a recompute from raw, per rebuilt day.
pub async fn verify_rebuilt(
    builder_ch: &Client,
    days: &[ProjectDay],
    registry: &RegistrySnapshot,
) -> Result<(), ChRestoreError> {
    let mut mismatches = 0;
    for day in days {
        let stored = builder_ch
            .query(STORED_AGG_DAY)
            .param("project", day.project_id)
            .param("environment", day.environment_id)
            .param("day", day.analytic_date)
            .fetch_optional::<Stored>()
            .await?
            .map(|row| AggDaySnapshot {
                project_id: day.project_id,
                environment_id: day.environment_id,
                analytic_date: day.analytic_date,
                metrics_v: row.metrics_v,
                visitors: row.visitors,
                visits: row.visits,
                pageviews: row.pageviews,
                events: row.events,
                server_events: row.server_events,
            });
        let recomputed = recompute_agg_day_snapshot(builder_ch, *day, registry)
            .await
            .map_err(metrilark_processing::builder::BuilderError::from)?;
        if !matches!(
            compare_day(stored.as_ref(), recomputed.as_ref()),
            VerifyOutcome::Match | VerifyOutcome::MissingBoth
        ) {
            mismatches += 1;
        }
    }
    if mismatches > 0 {
        return Err(ChRestoreError::AggDayMismatch { days: mismatches });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(project: u128, date: u32) -> ProjectDay {
        ProjectDay {
            project_id: Uuid::from_u128(project),
            environment_id: Uuid::from_u128(project + 100),
            analytic_date: NaiveDate::from_ymd_opt(2026, 12, date).expect("date"),
        }
    }

    #[test]
    fn restore_rebuild_counts_never_hide_an_undone_day() {
        assert!(rebuilt(&BuilderCounts::default()).is_ok());
        let built = BuilderCounts {
            days_built: 3,
            days_skipped: 1,
            ..BuilderCounts::default()
        };
        assert!(rebuilt(&built).is_ok());
        let contended = BuilderCounts {
            leader_contended: true,
            days_deferred: 1,
            ..BuilderCounts::default()
        };
        assert!(matches!(
            rebuilt(&contended),
            Err(ChRestoreError::Refused("restore_worker_running"))
        ));
        for undone in [
            BuilderCounts {
                paused: true,
                ..BuilderCounts::default()
            },
            BuilderCounts {
                days_deferred: 2,
                ..BuilderCounts::default()
            },
        ] {
            assert!(matches!(
                rebuilt(&undone),
                Err(ChRestoreError::Refused("rebuild_incomplete"))
            ));
        }
    }

    #[test]
    fn restore_rebuild_set_is_closed_days_and_key_days_once() {
        let set = rebuild_set(&[day(2, 3), day(1, 2)], &[day(1, 2), day(1, 1)]);
        assert_eq!(set, vec![day(1, 1), day(1, 2), day(2, 3)]);
        assert!(rebuild_set(&[], &[]).is_empty());
    }
}

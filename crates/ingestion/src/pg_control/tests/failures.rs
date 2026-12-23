//! `ingest_cp_read_failures_total{source}`: failed reads on the request path,
//! in background refreshes and of the budget snapshot are all counted.
use super::super::counter::{READ_FAILURES_TOTAL, ReadSource};
use super::super::engine::LoadLimits;
use super::fakes::{Reply, Rig};
use super::{advance, public, secs, served, settle};
use crate::http::ControlPlane;
use crate::http::tests::recorder::CounterLog;
use crate::pg_control::source::BudgetRead;
use std::collections::HashSet;

fn failures(log: &CounterLog, source: ReadSource) -> u64 {
    log.total(READ_FAILURES_TOTAL, &[("source", source.label())])
}

/// Before the counter only synchronous lookups showed a failing primary:
/// background refreshes and snapshot reads failed unseen.
#[tokio::test(start_paused = true)]
async fn every_failed_control_plane_read_is_counted_by_its_source() {
    let log = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&log);
    let rig = Rig::new();
    let key = public(1);
    served(&rig, &key).await;
    rig.loader.set(Reply::Fail);
    rig.budget.set(BudgetRead::Failed);
    advance(secs(45)).await;
    // A hot hit: served from the cache, refreshed in the background.
    served(&rig, &key).await;
    settle().await;
    assert_eq!(failures(&log, ReadSource::RecordBackground), 1);
    assert_eq!(failures(&log, ReadSource::Budget), 1);
    rig.core.refresh(&public(2)).await;
    rig.core.lookup(&public(3)).await;
    assert_eq!(failures(&log, ReadSource::Record), 2);
}

#[test]
fn read_failure_labels_are_a_closed_set() {
    let labels: HashSet<_> = ReadSource::ALL
        .iter()
        .map(|source| source.label())
        .collect();
    assert_eq!(
        labels,
        HashSet::from(["record", "record_queue", "record_background", "budget"])
    );
}

#[test]
fn load_limits_are_shares_of_the_pool() {
    let limits = |size| {
        let LoadLimits { sync, background } = LoadLimits::of_pool(size);
        (sync, background)
    };
    assert_eq!(
        limits(0),
        (1, 0),
        "a pool cannot be empty; never zero loads"
    );
    assert_eq!(limits(1), (1, 0), "at least one request load");
    assert_eq!(limits(2), (1, 0), "no background slot yet");
    assert_eq!(limits(3), (1, 1), "one connection still left over");
    assert_eq!(limits(4), (2, 1));
    assert_eq!(limits(5), (3, 1));
    assert_eq!(limits(9), (5, 1), "one background slot up to a pool of 9");
    assert_eq!(limits(10), (6, 2), "the default control_db pool");
    assert_eq!(limits(100), (60, 20));
}

/// `PgControl::new` takes its limits from the size of the pool it is given.
#[tokio::test]
async fn the_adapter_sizes_its_loads_from_its_pool() {
    for size in [1, 3, 10] {
        let options = sqlx::postgres::PgConnectOptions::new().port(1);
        let lazy = |size| {
            sqlx::postgres::PgPoolOptions::new()
                .max_connections(size)
                .connect_lazy_with(options.clone())
        };
        let control = super::super::PgControl::new(lazy(size), lazy(1), 1);
        assert_eq!(control.core.limits(), LoadLimits::of_pool(size), "{size}");
    }
}

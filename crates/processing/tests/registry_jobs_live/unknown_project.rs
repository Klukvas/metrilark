//! A ClickHouse row of a project the control plane does not know must not fail
//! the registry pass (ADR-0007 п. 4: older control-plane backup restored over
//! newer ClickHouse data). Before the fix the upsert raised 23503 and the one
//! transaction of the pass failed for every project.

use super::cp_pg::{World, key_row, name_row, registry_rows_of, seed_project};
use super::{INSERT_EVENT, ensure_clickhouse_schema, worker_client};
use chrono::{NaiveDate, TimeZone, Utc};
use metrics::{
    Counter, CounterFn, Gauge, Histogram, Key, KeyName, Metadata, Recorder, SharedString, Unit,
};
use metrilark_processing::{REGISTRY_JOB_UNKNOWN_PROJECT_ROWS_COUNTER, RegistryJobs};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use uuid::Uuid;

#[derive(Default)]
struct Total(AtomicU64);

impl CounterFn for Total {
    fn increment(&self, value: u64) {
        self.0.fetch_add(value, Ordering::SeqCst);
    }
    fn absolute(&self, value: u64) {
        self.0.store(value, Ordering::SeqCst);
    }
}

/// Sums the series under test; every other metric is dropped.
struct OneCounter {
    series: &'static str,
    total: Arc<Total>,
}

impl Recorder for OneCounter {
    fn describe_counter(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
    fn describe_gauge(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
    fn describe_histogram(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
    fn register_counter(&self, key: &Key, _: &Metadata<'_>) -> Counter {
        if key.name() == self.series {
            Counter::from_arc(self.total.clone())
        } else {
            Counter::noop()
        }
    }
    fn register_gauge(&self, _: &Key, _: &Metadata<'_>) -> Gauge {
        Gauge::noop()
    }
    fn register_histogram(&self, _: &Key, _: &Metadata<'_>) -> Histogram {
        Histogram::noop()
    }
}

/// A window of its own for every run: ClickHouse keeps the rows of earlier runs
/// (and of the sibling test, which reads 2031), and in a later run their
/// projects are unknown to a fresh control plane. The day is drawn from the run's
/// project id, somewhere in 2040-2094; a baseline pass over the still empty
/// window then makes every assertion a difference, so a leftover that happens
/// to share the window cannot change the result.
#[tokio::test]
#[ignore = "requires live PostgreSQL and ClickHouse (scripts/ci.sh --only integration)"]
async fn e6_live_pass_skips_rows_of_a_project_the_control_plane_lacks() {
    ensure_clickhouse_schema().await;
    let world = World::new().await;
    let known = seed_project(&world.admin).await;
    let unknown = Uuid::new_v4();
    let offset = i64::try_from(unknown.as_u128() % 20_000).unwrap();
    let first = NaiveDate::from_ymd_opt(2040, 1, 1).unwrap() + chrono::Duration::days(offset);
    let last = first + chrono::Duration::days(1);
    let now = Utc.from_utc_datetime(
        &(last + chrono::Duration::days(1))
            .and_hms_opt(12, 0, 0)
            .unwrap(),
    );
    let ch = worker_client();
    let jobs = RegistryJobs::new(world.collector_pool().await, ch.clone());
    let baseline = jobs.run_at(now).await.expect("baseline pass");

    for (project, day, value) in [
        (known, first, "a"),
        (known, last, "b"),
        (unknown, last, "c"),
        (unknown, last, "d"),
    ] {
        ch.query(INSERT_EVENT)
            .param("project", project)
            .param("environment", Uuid::new_v4())
            .param("day", day)
            .param("name", "signup")
            .param("key", "plan")
            .param("value", value)
            .execute()
            .await
            .expect("insert a raw event");
    }

    let total = Arc::new(Total::default());
    let recorder = OneCounter {
        series: REGISTRY_JOB_UNKNOWN_PROJECT_ROWS_COUNTER,
        total: total.clone(),
    };
    // Current-thread runtime: the thread-local recorder sees the whole pass.
    let counts = {
        let _installed = metrics::set_default_local_recorder(&recorder);
        jobs.run_at(now)
            .await
            .expect("a project unknown to the control plane must not fail the pass")
    };

    assert!(!counts.paused);
    assert_eq!(
        counts.property_keys_upserted - baseline.property_keys_upserted,
        1,
        "the known project only"
    );
    assert_eq!(
        counts.event_names_upserted - baseline.event_names_upserted,
        1,
        "the known project only"
    );
    let rows = counts.unknown_project_rows - baseline.unknown_project_rows;
    assert_eq!(rows, 2, "one key observation, one name observation");
    assert_eq!(
        counts.unknown_projects - baseline.unknown_projects,
        1,
        "the unknown project"
    );
    assert_eq!(
        total.0.load(Ordering::SeqCst) - baseline.unknown_project_rows,
        2,
        "counter grew by the observations"
    );

    assert_eq!(
        key_row(&world.admin, known, "plan").await,
        ("allowed".to_owned(), 2, false)
    );
    assert_eq!(name_row(&world.admin, known, "signup").await, (2, last));
    assert_eq!(registry_rows_of(&world.admin, unknown).await, (0, 0));

    // The same state on the next tick: still no failure, counted again.
    let again = jobs.run_at(now).await.expect("second pass");
    assert_eq!(again.unknown_project_rows, counts.unknown_project_rows);
}

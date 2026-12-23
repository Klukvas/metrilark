//! 4-06 S17 live checks of the mutation queue on the CI ClickHouse: windows,
//! order, the leader lock, the backup's KILL MUTATION, trial retention and
//! the property-key purge with its `diag_purge` count. The queue waits for
//! every unfinished mutation of the deletion tables and these tests stop
//! merges, so `scripts/ci.sh --only integration` runs them alone, one by one.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod fixtures;
#[allow(dead_code)]
#[path = "../maint_live/support.rs"]
mod support;

use chrono::Days;
use fixtures::{Lead, at, drained, key_rows, merges, old_ack, quarantine_row, queue};
use metrilark_processing::deletion::ch::keys::QUARANTINE_PURGED;
use metrilark_processing::deletion::ch::mutation::MaintTable;
use metrilark_processing::deletion::ch::queue::{KeyTarget, PurgeTarget, kill_for_backup};
use metrilark_processing::deletion::ch::retention::Floors;
use metrilark_processing::deletion::ch::step::ClickHousePurge;
use metrilark_processing::deletion::steps::{Step, StepOutcome};
use metrilark_storage::deletion_runner::jobs::{JobKind, JobState, OpenJob};
use std::sync::Arc;
use support::{builder, count, fresh_day, maint, maint_login, raw_row, visit};
use uuid::Uuid;

fn target(job: Uuid, projects: &[Uuid], acked_at: chrono::DateTime<chrono::Utc>) -> PurgeTarget {
    PurgeTarget {
        job,
        projects: projects.to_vec(),
        acked_at,
    }
}

#[tokio::test]
#[ignore = "needs compose ClickHouse; scripts/ci.sh --only integration"]
async fn mutation_batches_respect_windows_and_order() {
    let maint = maint().await;
    let ack = old_ack(&maint).await;
    let queue = queue(maint);
    let (keyed, old, young, trial) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let base = fresh_day();
    let (young_day, trial_day) = (base + Days::new(1), base + Days::new(2));
    raw_row("events_raw", keyed, base, "secret").await;
    visit(old, base).await;
    visit(young, young_day).await;
    visit(trial, trial_day).await;
    let floors = [Floors {
        project: trial,
        raw: None,
        agg: Some(trial_day + Days::new(1)),
    }];
    let want = || {
        queue.want_keys(KeyTarget {
            job: Uuid::new_v4(),
            project: keyed,
            keys: vec!["secret".into()],
            acked_at: ack,
        });
        queue.want(target(Uuid::new_v4(), &[young], ack));
        queue.want(target(
            Uuid::new_v4(),
            &[old],
            ack - chrono::Duration::minutes(5),
        ));
    };

    want();
    let outside = queue
        .tick(&mut Lead(true), &floors, at(0, 30))
        .await
        .expect("tick");
    assert!(
        outside.issued.is_empty(),
        "no batch before 01:00: {outside:?}"
    );

    want();
    let night = queue
        .tick(&mut Lead(true), &floors, at(1, 30))
        .await
        .expect("tick");
    let issued: Vec<(MaintTable, String)> = night
        .issued
        .iter()
        .map(|mutation| (mutation.table, mutation.id.clone()))
        .collect();
    let tables: Vec<MaintTable> = issued.iter().map(|(table, _)| *table).collect();
    assert_eq!(
        tables,
        vec![
            MaintTable::EventsRaw,
            MaintTable::Visits,
            MaintTable::Visits,
            MaintTable::Visits
        ],
        "key, then deletions by fence_ack age, then retention: {night:?}"
    );
    drained(&queue).await;
    let builder = builder();
    assert_eq!(count(&builder, "visits", old, base).await, 0);
    assert_eq!(count(&builder, "visits", young, young_day).await, 0);
    assert_eq!(count(&builder, "visits", trial, trial_day).await, 0);
    assert_eq!(key_rows(keyed, "secret").await, 0);
    assert_eq!(count(&maint_login(), "events_raw", keyed, base).await, 1);

    // A partition goes once per window: a late row waits for the day window.
    visit(old, base).await;
    queue.want(target(Uuid::new_v4(), &[old], ack));
    let again = queue
        .tick(&mut Lead(true), &[], at(2, 0))
        .await
        .expect("tick");
    assert!(again.issued.is_empty(), "{again:?}");
    queue.want(target(Uuid::new_v4(), &[old], ack));
    let day = queue
        .tick(&mut Lead(true), &[], at(10, 30))
        .await
        .expect("tick");
    assert_eq!(day.issued.len(), 1, "{day:?}");
    drained(&queue).await;
    assert_eq!(count(&builder, "visits", old, base).await, 0);
}

#[tokio::test]
#[ignore = "needs compose ClickHouse; scripts/ci.sh --only integration"]
async fn mutation_waits_for_day_build_lock() {
    let maint = maint().await;
    let ack = old_ack(&maint).await;
    let queue = queue(maint);
    let (project, day) = (Uuid::new_v4(), fresh_day());
    visit(project, day).await;

    queue.want(target(Uuid::new_v4(), &[project], ack));
    let held = queue
        .tick(&mut Lead(false), &[], at(1, 30))
        .await
        .expect("tick");
    assert!(held.contended && held.issued.is_empty(), "{held:?}");
    assert_eq!(count(&builder(), "visits", project, day).await, 1);

    queue.want(target(Uuid::new_v4(), &[project], ack));
    let led = queue
        .tick(&mut Lead(true), &[], at(1, 31))
        .await
        .expect("tick");
    assert_eq!(led.issued.len(), 1, "{led:?}");
    drained(&queue).await;
    assert_eq!(count(&builder(), "visits", project, day).await, 0);
}

#[tokio::test]
#[ignore = "needs compose ClickHouse; scripts/ci.sh --only integration"]
async fn missed_window_backup_kill_mutation_day_retry() {
    let maint = maint().await;
    let ack = old_ack(&maint).await;
    let queue = queue(maint.clone());
    let (project, day) = (Uuid::new_v4(), fresh_day());
    visit(project, day).await;
    merges(false).await;

    queue.want(target(Uuid::new_v4(), &[project], ack));
    let late = queue
        .tick(&mut Lead(true), &[], at(2, 55))
        .await
        .expect("tick");
    assert_eq!(late.issued.len(), 1, "{late:?}");
    queue.want(target(Uuid::new_v4(), &[project], ack));
    let after = queue
        .tick(&mut Lead(true), &[], at(3, 5))
        .await
        .expect("tick");
    assert!(after.waiting && after.issued.is_empty(), "{after:?}");

    let killed = kill_for_backup(&maint).await.expect("backup kill");
    merges(true).await;
    assert!(killed.contains(&late.issued[0]), "{killed:?}");
    queue.want(target(Uuid::new_v4(), &[project], ack));
    let still = queue
        .tick(&mut Lead(true), &[], at(3, 10))
        .await
        .expect("tick");
    assert!(!still.waiting && still.issued.is_empty(), "{still:?}");
    assert_eq!(count(&builder(), "visits", project, day).await, 1);

    queue.want(target(Uuid::new_v4(), &[project], ack));
    let retry = queue
        .tick(&mut Lead(true), &[], at(10, 5))
        .await
        .expect("tick");
    assert_eq!(retry.issued.len(), 1, "the day window takes it: {retry:?}");
    drained(&queue).await;
    assert_eq!(count(&builder(), "visits", project, day).await, 0);
}

#[tokio::test]
#[ignore = "needs compose ClickHouse; scripts/ci.sh --only integration"]
async fn trial_retention_deletes_partitions_below_d_minus_92() {
    let queue = queue(maint().await);
    let project = Uuid::new_v4();
    // 3-01 raises a trial's floors to D − 91; partitions up to D − 92 go.
    let floor = fresh_day() + Days::new(1);
    let below = floor - Days::new(1);
    for day in [below, floor] {
        visit(project, day).await;
        raw_row("events_raw", project, day, "plan").await;
    }
    let floors = [Floors {
        project,
        raw: Some(floor),
        agg: Some(floor),
    }];
    let report = queue
        .tick(&mut Lead(true), &floors, at(10, 30))
        .await
        .expect("tick");
    assert_eq!(report.issued.len(), 2, "{report:?}");
    drained(&queue).await;
    let (builder, maint) = (builder(), maint_login());
    assert_eq!(count(&builder, "visits", project, below).await, 0);
    assert_eq!(count(&maint, "events_raw", project, below).await, 0);
    assert_eq!(count(&builder, "visits", project, floor).await, 1);
    assert_eq!(count(&maint, "events_raw", project, floor).await, 1);
}

#[tokio::test]
#[ignore = "needs compose ClickHouse; scripts/ci.sh --only integration"]
async fn runner_writes_diag_purge_with_generation() {
    #[derive(Debug, PartialEq, clickhouse::Row, serde::Deserialize)]
    struct Purged {
        generation: u64,
        kind: String,
        value: u64,
    }
    let maint = maint().await;
    let ack = old_ack(&maint).await;
    let queue = Arc::new(queue(maint));
    let step = ClickHousePurge::new(queue.clone());
    let (organization, project, environment) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let day = fresh_day();
    raw_row("events_raw", project, day, "leaked_email").await;
    quarantine_row(
        organization,
        project,
        environment,
        7,
        day,
        r#"{"properties":{"leaked_email":"a@b.c"}}"#,
    )
    .await;
    quarantine_row(
        organization,
        project,
        environment,
        7,
        day,
        r#"{"name":"x"}"#,
    )
    .await;
    let job = OpenJob {
        id: Uuid::new_v4(),
        kind: JobKind::PropertyKeys,
        organization_id: organization,
        project_id: Some(project),
        property_keys: vec!["leaked_email".into()],
        state: JobState::Purging,
        lifecycle_seq: 1,
        cancel_pending: false,
        purge_after: ack,
        fence_acked_at: Some(ack),
        attempts: 0,
    };

    assert_eq!(step.run(&job).await.expect("step"), StepOutcome::Pending);
    let report = queue
        .tick(&mut Lead(true), &[], at(1, 30))
        .await
        .expect("tick");
    let tables: Vec<MaintTable> = report.issued.iter().map(|m| m.table).collect();
    assert_eq!(tables, vec![MaintTable::EventsRaw, MaintTable::Quarantine]);
    drained(&queue).await;
    assert_eq!(step.run(&job).await.expect("step"), StepOutcome::Done);
    assert_eq!(key_rows(project, "leaked_email").await, 0);

    let purged: Vec<Purged> = maint_login()
        .query("SELECT generation, kind, value FROM diag_purge WHERE project_id = {project:UUID}")
        .param("project", project)
        .fetch_all()
        .await
        .expect("diag_purge");
    assert_eq!(
        purged,
        vec![Purged {
            generation: 7,
            kind: QUARANTINE_PURGED.into(),
            value: 1
        }],
        "only the row that names the key goes, and is counted"
    );
}

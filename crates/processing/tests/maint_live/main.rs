//! 4-06 S16: the deletion primitives under the real `maint` of users.xml on
//! ClickHouse 26.8 (`scripts/ci.sh --only integration`). Each test owns its
//! table, because a mutation is named by the ids its ALTER added there.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod support;

use metrilark_processing::deletion::ch::MaintError;
use metrilark_processing::deletion::ch::mutation::{
    MaintTable, MutationStatus, Next, RawTable, delete_projects, drop_property_key, kill, next,
    status,
};
use metrilark_processing::deletion::ch::partitions::remaining;
use metrilark_processing::deletion::ch::zombie::{ZOMBIE_WAIT, ZombieStep, zombie_step};
use std::time::Duration;
use support::{
    builder, count, fresh_day, listed, maint, maint_login, raw_row, running, settled,
    stalled_insert, visit, worker,
};
use uuid::Uuid;

const FAILING_UPDATE: &str = "ALTER TABLE visits UPDATE events = events IN PARTITION {day:Date} WHERE throwIf(project_id = {project:UUID})";
const MUTATION_IDS: &str = "SELECT mutation_id FROM system.mutations WHERE database = currentDatabase() AND table = {table:String}";
const COMMANDS: &str = "SELECT command FROM system.mutations WHERE database = currentDatabase() AND table = {table:String} AND mutation_id = {id:String}";
const ROW: &str = "SELECT mapKeys(properties) AS properties, mapKeys(redacted_keys) AS redacted, removed_keys AS removed FROM events_raw_staging WHERE project_id = {project:UUID}";

#[tokio::test]
#[ignore = "needs compose ClickHouse; scripts/ci.sh --only integration"]
async fn maint_waits_zombie_insert_and_kills_old_worker_query() {
    let maint = maint().await;
    maint.ensure_maint().await.expect("maint login");
    let watcher = maint_login();
    let old = Uuid::new_v4().to_string();
    let _old_connection = stalled_insert(&old).await;
    listed(&watcher, &old).await;
    // A start is `now - elapsed` to the millisecond: keep clear of the ack.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let ack = maint.now().await.expect("clock");
    tokio::time::sleep(Duration::from_millis(500)).await;
    let late = Uuid::new_v4().to_string();
    let _late_connection = stalled_insert(&late).await;
    listed(&watcher, &late).await;

    let early = zombie_step(&maint, ack, ZOMBIE_WAIT).await.expect("step");
    assert!(
        matches!(early, ZombieStep::Wait(left) if left > Duration::from_secs(100)),
        "{early:?}"
    );
    let killed = zombie_step(&maint, ack, Duration::ZERO)
        .await
        .expect("step");
    assert_eq!(killed, ZombieStep::Killed(1));
    assert!(!running(&watcher, &old).await, "the old INSERT is gone");
    assert!(
        running(&watcher, &late).await,
        "an INSERT after the ack is verifying's"
    );
    assert_eq!(
        zombie_step(&maint, ack, Duration::ZERO)
            .await
            .expect("step"),
        ZombieStep::Clear
    );
    let wrong = metrilark_processing::deletion::ch::MaintClient::new(worker());
    assert!(matches!(
        wrong.ensure_maint().await,
        Err(MaintError::WrongUser)
    ));
}

/// `remaining_rows.ch.sql` sums scalar subqueries, each `Nullable(UInt64)`
/// on 26.8: without `ifNull` the sum does not decode as `u64`, the
/// ClickHouse purge step fails with `maint_clickhouse` and a job stays in
/// `deleting.purging` (4-06 tail).
#[tokio::test]
#[ignore = "needs compose ClickHouse; scripts/ci.sh --only integration"]
async fn remaining_rows_decode_for_absent_and_present_projects() {
    let maint = maint().await;
    let absent = Uuid::new_v4();
    assert_eq!(remaining(&maint, &[absent]).await.expect("decodes"), 0);
    let present = Uuid::new_v4();
    raw_row("events_raw", present, fresh_day(), "plan_tier").await;
    assert_eq!(remaining(&maint, &[present]).await.expect("decodes"), 1);
}

#[tokio::test]
#[ignore = "needs compose ClickHouse; scripts/ci.sh --only integration"]
async fn delete_in_partition_on_replacing_merge_tree() {
    let maint = maint().await;
    let (day, other_day) = (fresh_day(), fresh_day() + chrono::Days::new(400));
    let (deleted, neighbour) = (Uuid::new_v4(), Uuid::new_v4());
    for (project, on) in [(deleted, day), (deleted, other_day), (neighbour, day)] {
        support::raw_row("events_raw", project, on, "plan_tier").await;
    }
    let mutation = delete_projects(&maint, MaintTable::EventsRaw, day, &[deleted])
        .await
        .expect("mutation");
    assert_eq!(settled(&maint, &mutation).await, MutationStatus::Done);
    let reader = maint_login();
    assert_eq!(count(&reader, "events_raw", deleted, day).await, 0);
    assert_eq!(
        count(&reader, "events_raw", deleted, other_day).await,
        1,
        "other partitions stay"
    );
    assert_eq!(
        count(&reader, "events_raw", neighbour, day).await,
        1,
        "other projects stay"
    );
}

#[tokio::test]
#[ignore = "needs compose ClickHouse; scripts/ci.sh --only integration"]
async fn kill_mutation_and_retry() {
    let maint = maint().await;
    let day = fresh_day();
    let project = Uuid::new_v4();
    visit(project, day).await;
    // A mutation that fails on every attempt, issued as `maint` itself: KILL
    // MUTATION needs no grant beyond the table's ALTER (A-10 check).
    let reader = maint_login();
    let ids = |client: clickhouse::Client| async move {
        #[derive(clickhouse::Row, serde::Deserialize)]
        struct Row {
            mutation_id: String,
        }
        client
            .query(MUTATION_IDS)
            .param("table", "visits")
            .fetch_all::<Row>()
            .await
            .expect("ids")
            .into_iter()
            .map(|row| row.mutation_id)
            .collect::<std::collections::BTreeSet<_>>()
    };
    let before = ids(reader.clone()).await;
    reader
        .query(FAILING_UPDATE)
        .param("day", day)
        .param("project", project)
        .execute()
        .await
        .expect("failing mutation");
    let added: Vec<String> = ids(reader.clone())
        .await
        .difference(&before)
        .cloned()
        .collect();
    assert_eq!(added.len(), 1);
    let failing = metrilark_processing::deletion::ch::mutation::Mutation {
        table: MaintTable::Visits,
        id: added[0].clone(),
    };
    let failed = settled(&maint, &failing).await;
    assert!(
        matches!(failed, MutationStatus::Failed { .. }),
        "{failed:?}"
    );
    assert_eq!(next(failed, maint.now().await.expect("clock")), Next::Retry);
    kill(&maint, &failing).await.expect("kill");
    assert_eq!(
        status(&maint, &failing).await.expect("status"),
        MutationStatus::Gone
    );
    kill(&maint, &failing)
        .await
        .expect("a second kill is harmless");

    let retry = delete_projects(&maint, MaintTable::Visits, day, &[project])
        .await
        .expect("retry");
    assert_eq!(settled(&maint, &retry).await, MutationStatus::Done);
    assert_eq!(count(&builder(), "visits", project, day).await, 0);
}

#[tokio::test]
#[ignore = "needs compose ClickHouse; scripts/ci.sh --only integration"]
async fn property_key_mutation_references_key_by_hash() {
    let maint = maint().await;
    let day = fresh_day();
    let project = Uuid::new_v4();
    let name = format!("leaked_{}", Uuid::new_v4().simple());
    raw_row("events_raw_staging", project, day, &name).await;
    let hash = maint.key_hash(&name).await.expect("hash");
    let mutation = drop_property_key(&maint, RawTable::EventsRawStaging, day, project, hash)
        .await
        .expect("mutation");
    assert_eq!(settled(&maint, &mutation).await, MutationStatus::Done);

    #[derive(clickhouse::Row, serde::Deserialize)]
    struct Row {
        properties: Vec<String>,
        redacted: Vec<String>,
        removed: Vec<String>,
    }
    let reader = maint_login();
    let row = reader
        .query(ROW)
        .param("project", project)
        .fetch_one::<Row>()
        .await
        .expect("row");
    assert_eq!(row.properties, ["plan"]);
    assert!(row.redacted.is_empty());
    assert_eq!(row.removed, ["plan"]);

    #[derive(clickhouse::Row, serde::Deserialize)]
    struct Command {
        command: String,
    }
    let command = reader
        .query(COMMANDS)
        .param("table", "events_raw_staging")
        .param("id", mutation.id.as_str())
        .fetch_one::<Command>()
        .await
        .expect("command")
        .command;
    // system.mutations shows the text ClickHouse writes to mutation_*.txt.
    assert!(
        !command.contains(&name),
        "the name leaked into the mutation"
    );
    assert!(command.contains(&hash.to_string()), "{command}");
}

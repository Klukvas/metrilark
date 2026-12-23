//! 4-06 S18 live checks of `deleting.verifying` (ADR-0007 п. 12): every item
//! of the ClickHouse list under `maint` sees a planted row, a zombie INSERT
//! after the ack sends the job back to purging (and pages the second time),
//! and a property-key purge leaves no values. The tests issue and wait for
//! mutations, so `scripts/ci.sh --only integration` runs them alone, one by
//! one; the zombie test also needs the compose PostgreSQL.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod control_plane;
mod fakes;
#[allow(dead_code)]
#[path = "../../../storage/tests/billing_schema_live/fixture.rs"]
mod fixture;
#[allow(dead_code)]
#[path = "../../../storage/tests/billing_schema_live/lifecycle.rs"]
mod lifecycle;
mod plant;
#[allow(dead_code)]
#[path = "../deletion_runner_live/support.rs"]
mod runner_support;
#[allow(dead_code)]
#[path = "../../../storage/tests/lifecycle_fence_live/seed.rs"]
mod seed;
#[allow(dead_code)]
#[path = "../maint_live/support.rs"]
mod support;

use chrono::{Duration, Utc};
use fakes::{Bucket, Journal};
use fixture::Database;
use lifecycle::{organization, schedule};
use metrilark_processing::deletion::ch::MaintClient;
use metrilark_processing::deletion::ch::keys::Key;
use metrilark_processing::deletion::ch::mutation::{MaintTable, MutationStatus, delete_projects};
use metrilark_processing::deletion::ch::queue::MutationQueue;
use metrilark_processing::deletion::ch::step::ClickHousePurge;
use metrilark_processing::deletion::runner::Runner;
use metrilark_processing::deletion::steps::{Step, StepOutcome};
use metrilark_processing::deletion::verify::ch::{
    job_mutations, key_rows, project_rows, stale_parts,
};
use metrilark_processing::deletion::verify::{BuilderCycles, Verification};
use metrilark_storage::deletion_runner::jobs::{JobKind, JobState, OpenJob};
use metrilark_storage::export_store::{ExportObjectKey, ExportObjects, ExportPrefix};
use plant::KeyPlace;
use runner_support::{Clock, Memory, alerted, job_row, runner_pool};
use seed::{due_now, project};
use std::sync::Arc;
use support::{fresh_day, maint, settled};
use uuid::Uuid;

const KEY: &str = "leaked_email";

#[tokio::test]
#[ignore = "needs compose ClickHouse; scripts/ci.sh --only integration"]
async fn maint_verifying_full_list() {
    let maint = maint().await;
    let day = fresh_day();
    for table in MaintTable::ALL {
        let project = Uuid::new_v4();
        plant::row(table.as_str(), project, day).await;
        let rows = project_rows(&maint, &[project]).await.expect("rows");
        let hit: Vec<_> = rows
            .iter()
            .filter(|(_, n)| **n > 0)
            .map(|(t, _)| *t)
            .collect();
        assert_eq!(hit, vec![table.as_str()], "a row in {table:?}");
    }

    for (place, table) in [
        (KeyPlace::RawProperties, "events_raw"),
        (KeyPlace::RawRedacted, "events_raw"),
        (KeyPlace::RawRemoved, "events_raw"),
        (KeyPlace::StagingProperties, "events_raw_staging"),
        (KeyPlace::Dimension, "agg_dim_daily"),
        (KeyPlace::Diag, "diag_daily"),
        (KeyPlace::Quarantine, "quarantine"),
    ] {
        let project = Uuid::new_v4();
        plant::key(place, project, day, KEY).await;
        let key = Key::resolve(&maint, project, KEY).await.expect("key");
        let rows = key_rows(&maint, &key).await.expect("key rows");
        let hit: Vec<_> = rows
            .iter()
            .filter(|(_, n)| **n > 0)
            .map(|(t, _)| *t)
            .collect();
        assert_eq!(hit, vec![table], "the key in {place:?}");
        let other = Key::resolve(&maint, project, "leaked_phone")
            .await
            .expect("other key");
        let untouched = key_rows(&maint, &other).await.expect("other rows");
        assert!(
            untouched.values().all(|n| *n == 0),
            "{place:?}: another key's name is not this key"
        );
    }

    mutations_and_parts(&maint).await;
}

/// The job's mutation is listed with its state; the parts it replaced count
/// until removed; a detached part of its partition is found.
async fn mutations_and_parts(maint: &MaintClient) {
    let (project, day) = (Uuid::new_v4(), fresh_day());
    let since = maint.now().await.expect("clock") - Duration::seconds(1);
    support::visit(project, day).await;
    support::visit(project, day).await;
    let mutation = delete_projects(maint, MaintTable::Visits, day, &[project])
        .await
        .expect("mutation");
    assert_eq!(settled(maint, &mutation).await, MutationStatus::Done);

    let listed = job_mutations(maint, since, &[project])
        .await
        .expect("mutations");
    assert_eq!(listed.len(), 1);
    assert_eq!(
        (listed[0].table.as_str(), listed[0].done, listed[0].failed),
        ("visits", true, false)
    );
    assert_eq!(listed[0].partition, Some(day));
    let other = job_mutations(maint, since, &[Uuid::new_v4()])
        .await
        .expect("other");
    assert!(other.is_empty(), "only mutations naming the job's projects");

    let parts = stale_parts(maint, &listed).await.expect("parts");
    assert!(
        parts.inactive >= 2,
        "the two pre-mutation parts wait for removal: {parts:?}"
    );
    assert_eq!(parts.detached, 0);

    support::visit(project, day).await;
    plant::detach_visits(day).await;
    let parts = stale_parts(maint, &listed).await.expect("parts");
    assert!(
        parts.detached >= 1,
        "a detached part of the mutated partition: {parts:?}"
    );
    plant::drop_detached_visits(day).await;
    let parts = stale_parts(maint, &listed).await.expect("parts");
    assert_eq!(parts.detached, 0, "dropped again");
}

#[tokio::test]
#[ignore = "needs compose ClickHouse; scripts/ci.sh --only integration"]
async fn property_key_purge_leaves_no_values() {
    let maint = maint().await;
    let ack = maint.now().await.expect("clock") - Duration::hours(1);
    let queue = Arc::new(MutationQueue::new(maint.clone(), std::time::Duration::ZERO));
    let step = ClickHousePurge::new(queue.clone());
    let project = Uuid::new_v4();
    let (raw_day, agg_day) = (fresh_day(), fresh_day());
    for place in [
        KeyPlace::RawProperties,
        KeyPlace::RawRedacted,
        KeyPlace::RawRemoved,
        KeyPlace::StagingProperties,
        KeyPlace::Quarantine,
    ] {
        plant::key(place, project, raw_day, KEY).await;
    }
    for place in [KeyPlace::Dimension, KeyPlace::Diag] {
        plant::key(place, project, agg_day, KEY).await;
    }
    let job = key_job(project, ack);

    for _ in 0..4 {
        if step.run(&job).await.expect("step") == StepOutcome::Done {
            break;
        }
        let night = Utc::now()
            .date_naive()
            .and_hms_opt(1, 30, 0)
            .expect("night")
            .and_utc();
        queue.tick(&mut Lead, &[], night).await.expect("tick");
        wait_drained(&queue).await;
    }
    assert_eq!(step.run(&job).await.expect("step"), StepOutcome::Done);

    let key = Key::resolve(&maint, project, KEY).await.expect("key");
    let left = key_rows(&maint, &key).await.expect("key rows");
    assert!(
        left.values().all(|n| *n == 0),
        "no trace of the key: {left:?}"
    );
    let kept = Key::resolve(&maint, project, "plan")
        .await
        .expect("kept key");
    assert!(
        key_rows(&maint, &kept).await.expect("kept")["events_raw"] > 0,
        "the events stay, only the key goes"
    );
    let mutations = job_mutations(&maint, ack, &[project])
        .await
        .expect("mutations");
    assert!(!mutations.is_empty());
    assert!(
        mutations.iter().all(|m| m.done && !m.failed),
        "{mutations:?}"
    );
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL and ClickHouse; scripts/ci.sh --only integration"]
async fn zombie_insert_after_ack_returns_job_to_purging() {
    let maint = maint().await;
    let database = Database::new().await;
    let db = &database.admin;
    let org = organization(db).await;
    let site = project(db, org, "Verified site").await;
    let job = schedule(db, ("project", site), Some(org.owner))
        .await
        .expect("schedule");
    due_now(db, job).await;
    control_plane::plant_domain(db, site).await;
    let bucket = Arc::new(Bucket::default());
    bucket.insert(&ExportObjectKey::new(org.id, site, Uuid::new_v4()));
    let cycles = Arc::new(BuilderCycles::default());
    let verifier = Verification::new(
        runner_pool(db).await,
        maint.clone(),
        Box::new(Journal(0)),
        bucket.clone(),
        cycles.clone(),
    );
    let runner = Runner::new(
        runner_pool(db).await,
        Arc::new(Memory::default()),
        Clock,
        Vec::<Box<dyn Step>>::new(),
        Box::new(verifier),
    );
    let mut journal = runner_support::Journal {
        leads: true,
        cursor: i64::MAX,
    };
    let mut tick = async || runner.tick(&mut journal, Utc::now()).await.expect("tick");
    tick().await; // fence
    tick().await; // ack, purging
    tick().await; // no steps: verifying
    assert_eq!(job_row(db, job).await.0, "deleting.verifying");

    control_plane::backend_key_name(db, site, Some("Restored key")).await;
    let day = fresh_day();
    support::raw_row("events_raw", site, day, KEY).await;
    let waiting = tick().await;
    assert!(
        waiting.alerts.is_empty() && waiting.advanced.is_empty(),
        "no builder cycle yet"
    );
    builder_cycle(&maint, &cycles).await;
    let found = tick().await;
    assert!(alerted(&found, "deletion_verify_found_rows", job));
    assert_eq!(job_row(db, job).await.0, "deleting.purging");
    let stored = control_plane::verification(db, job).await;
    assert_eq!(
        stored["found"],
        serde_json::json!(["clickhouse_rows", "export_objects", "control_plane_rows"])
    );
    assert_eq!(stored["clickhouse"]["rows"]["events_raw"], 1);
    assert_eq!(stored["version"], 3);
    let mut dirty = stored["control_plane"]["with_rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|name| name.as_str().unwrap())
        .collect::<Vec<_>>();
    dirty.sort_unstable();
    assert_eq!(dirty, ["backend_key", "project_domain"]);
    assert!(!stored.to_string().contains("Restored key"));

    tick().await; // back to verifying
    tick().await; // entered again: waits for a new cycle
    builder_cycle(&maint, &cycles).await;
    let again = tick().await;
    assert!(
        alerted(&again, "deletion_verify_found_rows_again", job),
        "a repeat pages"
    );

    plant::drop_raw_day(day).await;
    control_plane::drop_domain(db, site).await;
    control_plane::backend_key_name(db, site, None).await;
    bucket
        .delete_prefix(&ExportPrefix::project(org.id, site))
        .await
        .expect("objects gone");
    tick().await; // verifying
    tick().await; // waits for a cycle
    builder_cycle(&maint, &cycles).await;
    tick().await;
    assert_eq!(job_row(db, job).await.0, "deleted");
    let proof = control_plane::verification(db, job).await;
    assert!(proof.get("found").is_none(), "{proof}");
    assert_eq!(
        (proof["version"].clone(), proof["kind"].clone()),
        (3.into(), "project".into())
    );
    assert_eq!(proof["control_plane"]["with_rows"], serde_json::json!([]));
    let checked = proof["control_plane"]["checked"].as_array().unwrap();
    assert_eq!(
        checked
            .iter()
            .filter(|name| name.as_str() == Some("backend_key"))
            .count(),
        1
    );
    assert_eq!(proof["journal"]["rows"], 0);
    assert_eq!(proof["exports"]["objects"], 0);
}

fn key_job(project: Uuid, ack: chrono::DateTime<Utc>) -> OpenJob {
    OpenJob {
        id: Uuid::new_v4(),
        kind: JobKind::PropertyKeys,
        organization_id: project,
        project_id: Some(project),
        property_keys: vec![KEY.into()],
        state: JobState::Purging,
        lifecycle_seq: 1,
        cancel_pending: false,
        purge_after: ack,
        fence_acked_at: Some(ack),
        attempts: 0,
    }
}

/// The processing leader lock, held.
struct Lead;

impl metrilark_processing::deletion::ack::JournalSide for Lead {
    async fn lead(&mut self) -> Result<bool, metrilark_processing::journal::LeaderError> {
        Ok(true)
    }
    async fn cursor_registry_seq(
        &mut self,
    ) -> Result<i64, metrilark_processing::journal::LeaderError> {
        Ok(0)
    }
}

async fn wait_drained(queue: &MutationQueue) {
    for _ in 0..120 {
        if queue.purged(&[]).await.expect("unfinished") {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    panic!("mutations did not finish");
}

/// A builder cycle that started after the job entered verifying, on
/// ClickHouse's clock, as the worker records it.
async fn builder_cycle(maint: &MaintClient, cycles: &BuilderCycles) {
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    cycles.finished(maint.now().await.expect("clock"));
}

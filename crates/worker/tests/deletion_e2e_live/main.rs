//! 4-06 S21 end-to-end checks of ADR-0007 «Проверка» through the worker's
//! deletion cycle: the runner, its four purge steps, the mutation queue and
//! verifying under one leader turn, on a fresh control plane, a journal
//! clone and the compose ClickHouse. `scripts/ci/deletion_e2e.py` (from the
//! journal-schema step) passes the clone in `METRILARK_PURGE_JOURNAL_*` and
//! runs each test alone: they issue mutations and wait for them.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod control;
#[allow(dead_code)]
#[path = "../../../processing/tests/deletion_verify_live/fakes.rs"]
mod fakes;
#[allow(dead_code)]
#[path = "../../../storage/tests/billing_schema_live/fixture.rs"]
mod fixture;
#[allow(dead_code)]
#[path = "../../../processing/tests/journal_purge_live/fixture.rs"]
mod journal;
#[allow(dead_code)]
#[path = "../../../storage/tests/billing_schema_live/lifecycle.rs"]
mod lifecycle;
#[allow(dead_code)]
#[path = "../../../processing/tests/deletion_runner_live/support.rs"]
mod runner_support;
#[allow(dead_code)]
#[path = "../../../storage/tests/lifecycle_fence_live/seed.rs"]
mod seed;
mod stack;
#[allow(dead_code)]
#[path = "../../../processing/tests/maint_live/support.rs"]
mod support;

use control::{
    CANCELLED, DELETED, cancel_with_copy, dates, letters, lifecycle_events, registry_project,
    snippet_values, suspended, verification,
};
use journal::{Entity, PURGED, World};
use lifecycle::{cancel, due, organization, schedule};
use metrilark_storage::export_store::{ExportObjectKey, ExportObjects, ExportPrefix};
use metrilark_storage::lifecycle_copy::{CopyStore, LifecycleKey};
use seed::{due_now, member, project, registry, state};
use stack::{Stack, next_window};
use support::{builder, count, fresh_day, raw_row, visit, worker};
use uuid::Uuid;

/// Rows of the entity in the journal's three purged tables.
async fn journal_rows(world: &World, entity: &Entity) -> i64 {
    let mut rows = 0;
    for table in PURGED {
        rows += world.rows(table, entity).await;
    }
    rows
}

/// Raw rows and a visit of the project on a day of its own.
async fn plant_analytics(project: Uuid) -> chrono::NaiveDate {
    let day = fresh_day();
    raw_row("events_raw", project, day, "plan").await;
    visit(project, day).await;
    day
}

async fn analytics_rows(project: Uuid, day: chrono::NaiveDate) -> u64 {
    count(&worker(), "events_raw", project, day).await
        + count(&builder(), "visits", project, day).await
}

#[tokio::test]
#[ignore = "needs the journal clone, compose PostgreSQL and ClickHouse"]
async fn project_deletion_end_to_end_reaches_deleted_within_window() {
    let stack = Stack::open().await;
    let db = stack.db();
    let org = organization(db).await;
    let site = project(db, org, "Doomed").await;
    let entity = stack.entity(org, site).await;
    stack.world.insert_events(&entity, 40).await;
    stack.world.insert_keys(&entity, 40, 5).await;
    stack.world.process_all().await;
    let day = plant_analytics(site).await;
    stack
        .bucket
        .insert(&ExportObjectKey::new(org.id, site, Uuid::new_v4()));
    let job = schedule(db, ("project", site), Some(org.owner))
        .await
        .expect("owner schedules the deletion");
    due_now(db, job).await;

    let deleted_at = stack.until(job, DELETED).await;

    assert!(
        deleted_at < next_window() + chrono::Duration::hours(2),
        "deleted inside the first window"
    );
    assert_eq!(journal_rows(&stack.world, &entity).await, 0);
    assert_eq!(analytics_rows(site, day).await, 0);
    let left = stack
        .bucket
        .list(&ExportPrefix::project(org.id, site))
        .await
        .expect("bucket");
    assert!(left.is_empty(), "{left:?}");
    assert!(verification(db, job).await.is_some(), "the proof is kept");
    // The fence keys the registry entry by the job (lifecycle_fence migration)
    // and names the project in `project_id`.
    assert_eq!(registry(db, org).await, vec![("project".to_owned(), job)]);
    assert_eq!(registry_project(db, job).await, Some(site));
}

/// ADR-0007: an event accepted inside the key cache minute after the
/// request is journaled, billable and processed; the deletion removes it
/// from ClickHouse, and the journal holds nothing a replay could bring back.
/// A neighbour project of the same organization keeps its journal rows and
/// its ClickHouse rows, so every zero below is a purge, not an empty read.
#[tokio::test]
#[ignore = "needs the journal clone, compose PostgreSQL and ClickHouse"]
async fn deletion_during_ingest_then_replay_returns_nothing() {
    let stack = Stack::open().await;
    let db = stack.db();
    let org = organization(db).await;
    let site = project(db, org, "Busy").await;
    let neighbour = project(db, org, "Neighbour").await;
    let entity = stack.entity(org, site).await;
    let kept = stack.entity(org, neighbour).await;
    stack.world.insert_events(&kept, 4).await;
    stack.world.insert_keys(&kept, 4, 2).await;
    let job = schedule(db, ("project", site), Some(org.owner))
        .await
        .expect("owner schedules the deletion");
    // Accepted with the cached key after the request, then processed.
    stack.world.insert_events(&entity, 3).await;
    stack.world.insert_keys(&entity, 3, 2).await;
    stack.world.process_all().await;
    let day = plant_analytics(site).await;
    let neighbour_day = plant_analytics(neighbour).await;
    assert_eq!(journal_rows(&stack.world, &entity).await, 3 + 3 + 2);
    assert!(analytics_rows(site, day).await > 0);
    let neighbour_journal = journal_rows(&stack.world, &kept).await;
    let neighbour_analytics = analytics_rows(neighbour, neighbour_day).await;
    assert_eq!(neighbour_journal, 4 + 4 + 2);
    assert!(neighbour_analytics > 0);
    due_now(db, job).await;

    stack.until(job, DELETED).await;

    assert_eq!(analytics_rows(site, day).await, 0);
    // A replay reads the journal from its start, past every cursor: the
    // counts are of whole tables, so nothing of the project is left to read.
    assert_eq!(journal_rows(&stack.world, &entity).await, 0);
    assert_eq!(journal_rows(&stack.world, &kept).await, neighbour_journal);
    assert_eq!(
        analytics_rows(neighbour, neighbour_day).await,
        neighbour_analytics,
        "the purge is scoped to the deleted project"
    );
    // The replay itself: the neighbour keeps sending, and the worker's
    // processor passes over the whole journal again. The purge took the
    // project's events, the journal's last ones, so the pass needs new events
    // to move the cursor: H never moves back (`commit_processing` refuses).
    stack.world.insert_events(&kept, 2).await;
    stack.replay().await;
    assert_eq!(
        analytics_rows(site, day).await,
        0,
        "the replay returns nothing"
    );
    assert_eq!(journal_rows(&stack.world, &entity).await, 0);
}

#[tokio::test]
#[ignore = "needs the journal clone, compose PostgreSQL and ClickHouse"]
async fn cancel_in_window_restores_keys_without_snippet_change() {
    let stack = Stack::open().await;
    let db = stack.db();
    let org = organization(db).await;
    let site = project(db, org, "Kept").await;
    let entity = stack.entity(org, site).await;
    stack.world.insert_events(&entity, 5).await;
    stack.world.process_all().await;
    let day = plant_analytics(site).await;
    let snippet = snippet_values(db, site).await;
    let job = schedule(db, ("project", site), Some(org.owner))
        .await
        .expect("owner schedules the deletion");
    let paused = suspended(db, site).await;
    assert!(
        !paused.is_empty() && paused.iter().all(|on| *on),
        "{paused:?}"
    );

    cancel(db, org, job).await;
    let start = next_window();
    for minute in 0..3 {
        stack.tick(start + chrono::Duration::minutes(minute)).await;
    }

    assert_eq!(state(db, job).await, CANCELLED);
    let restored = suspended(db, site).await;
    assert!(
        restored.iter().all(|on| !on),
        "the same keys work again: {restored:?}"
    );
    assert_eq!(
        snippet_values(db, site).await,
        snippet,
        "the snippet is unchanged"
    );
    assert!(registry(db, org).await.is_empty(), "no registry entry");
    assert_eq!(stack.world.rows("event", &entity).await, 5);
    assert!(analytics_rows(site, day).await > 0, "data is in place");
}

/// The unpaid organization's job is an ordinary organization deletion; its
/// "deleted" letter goes to the owner only.
#[tokio::test]
#[ignore = "needs the journal clone, compose PostgreSQL and ClickHouse"]
async fn autodelete_job_runs_as_ordinary_deletion() {
    let stack = Stack::open().await;
    let db = stack.db();
    let org = organization(db).await;
    let admin = member(db, org, "admin").await;
    let site = project(db, org, "Unpaid").await;
    let entity = stack.entity(org, site).await;
    stack.world.insert_events(&entity, 5).await;
    stack.world.process_all().await;
    due(db, org).await;
    let job = schedule(db, ("organization", org.id), None)
        .await
        .expect("the auto-deletion schedules");
    due_now(db, job).await;

    stack.until(job, DELETED).await;

    assert_eq!(journal_rows(&stack.world, &entity).await, 0);
    let deleted: Vec<Option<Uuid>> = letters(db, job)
        .await
        .into_iter()
        .filter(|(_, kind, _)| kind == "organization.deleted")
        .map(|(user, _, _)| user)
        .collect();
    assert_eq!(deleted, vec![Some(org.owner)], "not the admin {admin}");
}

/// The request letters quote their own moment plus seven days as the end of
/// the cancel window, so the window the job records must be exactly that; the
/// "deleted" letter is queued when the job completes, after the window, and
/// only for the job that completed; the copy holds every event with its
/// event name and moment as the control plane recorded them.
#[tokio::test]
#[ignore = "needs the journal clone, compose PostgreSQL and ClickHouse"]
async fn deletion_letters_have_dates_and_copy_has_every_event() {
    let stack = Stack::open().await;
    let db = stack.db();
    let org = organization(db).await;
    let site = project(db, org, "Twice").await;
    // The journal purge waits while processing has never moved (cleanup
    // ancestry `bottom`); in production the processor always has.
    let entity = stack.entity(org, site).await;
    stack.world.insert_events(&entity, 3).await;
    stack.world.process_all().await;
    let first = schedule(db, ("project", site), Some(org.owner))
        .await
        .expect("first request");
    assert_window_is_seven_days(db, first).await;
    cancel_with_copy(db, org.owner, first, stack.copy.as_ref()).await;
    let second = schedule(db, ("project", site), Some(org.owner))
        .await
        .expect("second request");
    assert_window_is_seven_days(db, second).await;
    due_now(db, second).await;

    let deleted_at = stack.until(second, DELETED).await;
    // The `deleted` event reaches the copy on the next cycle.
    stack.tick(deleted_at + chrono::Duration::minutes(1)).await;

    assert_eq!(journal_rows(&stack.world, &entity).await, 0);
    assert_eq!(state(db, first).await, CANCELLED);
    assert_eq!(
        dates(db, first).await.2,
        None,
        "a cancelled job never completes"
    );
    assert!(
        !letters(db, first)
            .await
            .iter()
            .any(|(_, kind, _)| kind.ends_with(".deleted")),
        "no deleted letter for the cancelled request"
    );
    let (_, purge_after, completed) = dates(db, second).await;
    let completed = completed.expect("the job completed");
    assert!(completed >= purge_after, "deleted only after the window");
    let deleted: Vec<_> = letters(db, second)
        .await
        .into_iter()
        .filter(|(_, kind, _)| kind == "project.deleted")
        .collect();
    assert_eq!(deleted.len(), 1, "{deleted:?}");
    assert_eq!(deleted[0].0, Some(org.owner));
    let queued_at = deleted[0].2;
    assert!(
        (queued_at - completed).num_seconds().abs() < 60,
        "the letter quotes the moment of deletion: {queued_at} vs {completed}"
    );
    assert!(queued_at >= purge_after, "{queued_at} before {purge_after}");

    let events = lifecycle_events(db, &[first, second]).await;
    let named: Vec<(Uuid, &str)> = events
        .iter()
        .map(|(_, job, event, _)| (*job, event.as_str()))
        .collect();
    assert_eq!(
        named,
        vec![
            (first, "scheduled"),
            (first, "cancelled"),
            (second, "scheduled"),
            (second, "deleted"),
        ]
    );
    for (lifecycle_seq, deletion_job_id, event, at) in events {
        let key = LifecycleKey {
            lifecycle_seq,
            deletion_job_id,
            event: event.clone(),
        }
        .key();
        let body = stack
            .copy
            .get(&key)
            .await
            .expect("copy")
            .unwrap_or_else(|| panic!("{key} is not in the copy: {:?}", stack.copy.keys()));
        let body: serde_json::Value = serde_json::from_slice(&body).expect("copy body");
        assert_eq!(body["event"], event.as_str(), "{key}");
        let copied: chrono::DateTime<chrono::Utc> =
            serde_json::from_value(body["at"].clone()).expect("copied moment");
        assert_eq!(copied, at, "{key} carries the recorded moment");
    }
}

/// `purge_after` is `requested_at` plus exactly seven days, the end of the
/// window the request letter names (its moment plus seven days).
async fn assert_window_is_seven_days(db: &sqlx::PgPool, job: Uuid) {
    let (requested, purge_after, completed) = dates(db, job).await;
    assert_eq!(purge_after - requested, chrono::Duration::days(7), "{job}");
    assert_eq!(completed, None);
}

//! 4-06 S14: the runner core on a live migrated control plane under
//! `cp_deletion_runner` (`scripts/ci.sh --only integration`). The copy, the
//! journal side and the ack clock are fakes: the copy writer, the
//! leader lock and the clock have their own live tests (S13, 3-07, S16).
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

#[path = "../../../storage/tests/billing_schema_live/fixture.rs"]
mod fixture;
#[allow(dead_code)]
#[path = "../../../storage/tests/billing_schema_live/lifecycle.rs"]
mod lifecycle;
#[allow(dead_code)]
#[path = "../../../storage/tests/lifecycle_fence_live/seed.rs"]
mod seed;
mod support;

use chrono::{TimeDelta, TimeZone, Utc};
use fixture::Database;
use lifecycle::{Org, organization, schedule};
use metrilark_processing::deletion::runner::{EXHAUSTED_RETRY_AFTER, RETRY_AFTER};
use metrilark_processing::deletion::steps::Step;
use metrilark_storage::deletion_runner::advance::Advance;
use metrilark_storage::deletion_runner::jobs::MAX_ATTEMPTS;
use seed::{due_now, project};
use sqlx::PgPool;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use support::{
    Counted, Counters, Journal, Memory, ack_moment, alerted, cancel_only_in_copy, job_row,
    last_failed_at, lose_scheduled_copy, outbox_rows, runner, tick,
};
use uuid::Uuid;

async fn due_project_job(db: &PgPool) -> (Org, Uuid, Uuid) {
    let org = organization(db).await;
    let site = project(db, org, "Runner site").await;
    let job = schedule(db, ("project", site), Some(org.owner))
        .await
        .expect("schedule");
    due_now(db, job).await;
    (org, site, job)
}

fn leading(cursor: i64) -> Journal {
    Journal {
        leads: true,
        cursor,
    }
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn fence_requires_scheduled_in_copy() {
    let database = Database::new().await;
    let db = &database.admin;
    let (_, _, lost) = due_project_job(db).await;
    let (_, _, cancelled) = due_project_job(db).await;
    let (_, _, ready) = due_project_job(db).await;
    lose_scheduled_copy(db, lost).await;
    let store = Arc::new(Memory::default());
    cancel_only_in_copy(db, &store, cancelled, Utc::now()).await;
    let runner = runner(db, store.clone(), Vec::new()).await;

    let report = tick(&runner, &mut leading(0)).await;
    assert_eq!(
        report.fenced,
        vec![ready],
        "only the job whose schedule is in the copy"
    );
    assert_eq!(job_row(db, lost).await.0, "deleting.scheduled");
    assert!(alerted(&report, "fence_copy_missing", lost));
    assert_eq!(
        job_row(db, cancelled).await.0,
        "cancelled",
        "a later cancel wins"
    );
    assert_eq!(job_row(db, ready).await.0, "deleting.fenced");
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn runner_applies_cancel_from_copy_put_without_commit() {
    let database = Database::new().await;
    let db = &database.admin;
    let org = organization(db).await;
    let site = project(db, org, "Runner site").await;
    // Inside the window: a cancel applies whether or not the fence is due.
    let job = schedule(db, ("project", site), Some(org.owner))
        .await
        .expect("schedule");
    let store = Arc::new(Memory::default());
    let at = Utc.with_ymd_and_hms(2026, 12, 16, 9, 30, 0).unwrap();
    let burned = cancel_only_in_copy(db, &store, job, at).await;
    let runner = runner(db, store.clone(), Vec::new()).await;

    let report = tick(&runner, &mut leading(0)).await;
    assert_eq!(report.cancelled_from_copy, vec![job]);
    assert!(alerted(&report, "lifecycle_cancel_from_copy", job));
    let (state, seq, ..) = job_row(db, job).await;
    assert_eq!(
        (state.as_str(), seq),
        ("cancelled", burned),
        "the number the lost COMMIT burned"
    );
    let event: (String, chrono::DateTime<Utc>) =
        sqlx::query_as("SELECT event,at FROM public.lifecycle_event WHERE lifecycle_seq=$1")
            .bind(burned)
            .fetch_one(db)
            .await
            .expect("event");
    assert_eq!(event, ("cancelled".to_owned(), at));
    let project_state: String =
        sqlx::query_scalar("SELECT lifecycle_state FROM public.project WHERE id=$1")
            .bind(site)
            .fetch_one(db)
            .await
            .expect("project");
    assert_eq!(project_state, "active");

    let again = tick(&runner, &mut leading(0)).await;
    assert!(again.alerts.is_empty(), "applied once: {:?}", again.alerts);
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn fence_ack_waits_for_in_flight_batch() {
    let database = Database::new().await;
    let db = &database.admin;
    let (_, _, job) = due_project_job(db).await;
    let store = Arc::new(Memory::default());
    let runner = runner(db, store.clone(), Vec::new()).await;
    assert_eq!(tick(&runner, &mut leading(0)).await.fenced, vec![job]);
    let entry: i64 =
        sqlx::query_scalar("SELECT registry_seq FROM public.deletion_registry WHERE id=$1")
            .bind(job)
            .fetch_one(db)
            .await
            .expect("entry");

    // The cursor passed the entry but the copy does not hold it yet.
    store.refuse_registry.store(true, Ordering::SeqCst);
    let report = tick(&runner, &mut leading(entry)).await;
    assert!(report.acked.is_empty());
    assert_eq!(job_row(db, job).await.2, None);

    // The copy holds it; a batch started before the fence is still in flight.
    store.refuse_registry.store(false, Ordering::SeqCst);
    let report = tick(&runner, &mut leading(entry - 1)).await;
    assert!(
        report.acked.is_empty(),
        "the cursor has not reached the entry"
    );
    assert!(store.keys().iter().any(|key| key.starts_with("registry/")));

    let report = tick(&runner, &mut leading(entry)).await;
    assert_eq!(report.acked, vec![job]);
    assert_eq!(report.advanced, vec![(job, Advance::Purging)]);
    let (state, _, acked_at, ..) = job_row(db, job).await;
    assert_eq!(state, "deleting.purging");
    assert_eq!(acked_at, Some(ack_moment()), "the moment of the ack clock");
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn runner_step_resumes_after_restart() {
    let database = Database::new().await;
    let db = &database.admin;
    let (_, _, job) = due_project_job(db).await;
    let first = Arc::new(Counters::default());
    let second = Arc::new(Counters::default());
    second.failures_left.store(1, Ordering::SeqCst);
    let steps = |first: &Arc<Counters>, second: &Arc<Counters>| -> Vec<Box<dyn Step>> {
        vec![
            Box::new(Counted {
                name: "first",
                counters: first.clone(),
            }),
            Box::new(Counted {
                name: "second",
                counters: second.clone(),
            }),
        ]
    };
    let store = Arc::new(Memory::default());
    let before = runner(db, store.clone(), steps(&first, &second)).await;
    let mut journal = leading(i64::MAX);
    tick(&before, &mut journal).await; // fence
    tick(&before, &mut journal).await; // copy the entry, ack, purging
    let failed = tick(&before, &mut journal).await;
    assert_eq!(failed.failed, vec![(job, "fixture_step_unavailable")]);
    let (state, _, _, attempts, last_error) = job_row(db, job).await;
    assert_eq!((state.as_str(), attempts), ("deleting.purging", 1));
    assert_eq!(last_error.as_deref(), Some("fixture_step_unavailable"));
    tick(&before, &mut journal).await;
    assert_eq!(
        second.runs.load(Ordering::SeqCst),
        1,
        "the job waits after a failure"
    );

    // A new process: no memory of the wait, the steps run again from the top.
    let after = runner(db, store, steps(&first, &second)).await;
    let resumed = tick(&after, &mut journal).await;
    assert_eq!(resumed.advanced, vec![(job, Advance::Verifying)]);
    assert_eq!(
        first.runs.load(Ordering::SeqCst),
        2,
        "the done step is asked again"
    );
    assert_eq!(
        first.effects.load(Ordering::SeqCst),
        1,
        "and does nothing twice"
    );
    assert_eq!(second.effects.load(Ordering::SeqCst), 1);
    let (state, _, _, attempts, last_error) = job_row(db, job).await;
    assert_eq!(
        (state.as_str(), attempts, last_error),
        ("deleting.verifying", 0, None)
    );
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn runner_retries_an_exhausted_job_once_a_day() {
    let database = Database::new().await;
    let db = &database.admin;
    let (_, _, job) = due_project_job(db).await;
    let step = Arc::new(Counters::default());
    step.failures_left.store(1, Ordering::SeqCst);
    let steps: Vec<Box<dyn Step>> = vec![Box::new(Counted {
        name: "only",
        counters: step.clone(),
    })];
    let runner = runner(db, Arc::new(Memory::default()), steps).await;
    let mut journal = leading(i64::MAX);
    tick(&runner, &mut journal).await; // fence
    tick(&runner, &mut journal).await; // copy the entry, ack, purging
    sqlx::query("UPDATE public.deletion_job SET attempts=$2 WHERE id=$1")
        .bind(job)
        .bind(MAX_ATTEMPTS - 1)
        .execute(db)
        .await
        .expect("one attempt left");

    let failed = tick(&runner, &mut journal).await;
    assert_eq!(failed.failed, vec![(job, "fixture_step_unavailable")]);
    assert_eq!(job_row(db, job).await.3, MAX_ATTEMPTS, "the fifth failure");
    // The fifth failure already waits a day, not the short backoff: six
    // attempts in 24 h would break the data model's bound.
    let short_wait = runner
        .tick(
            &mut journal,
            Utc::now() + RETRY_AFTER + TimeDelta::minutes(1),
        )
        .await
        .expect("tick");
    assert!(alerted(&short_wait, "deletion_job_attempts_exhausted", job));
    assert_eq!(step.runs.load(Ordering::SeqCst), 1, "no sixth try");
    let waiting = runner
        .tick(
            &mut journal,
            Utc::now() + EXHAUSTED_RETRY_AFTER - TimeDelta::minutes(1),
        )
        .await
        .expect("tick");
    assert!(alerted(&waiting, "deletion_job_attempts_exhausted", job));
    assert_eq!(step.runs.load(Ordering::SeqCst), 1, "one try a day");

    let next_day = runner
        .tick(
            &mut journal,
            Utc::now() + EXHAUSTED_RETRY_AFTER + TimeDelta::minutes(1),
        )
        .await
        .expect("tick");
    assert_eq!(next_day.advanced, vec![(job, Advance::Verifying)]);
    let (state, _, _, attempts, last_error) = job_row(db, job).await;
    assert_eq!(
        (state.as_str(), attempts, last_error),
        ("deleting.verifying", 0, None)
    );
}

/// A purging job whose only step always fails, and its counters.
async fn failing_purge(db: &PgPool) -> (Uuid, Arc<Counters>, Arc<Memory>) {
    let (_, _, job) = due_project_job(db).await;
    let step = Arc::new(Counters::default());
    step.failures_left.store(usize::MAX, Ordering::SeqCst);
    let store = Arc::new(Memory::default());
    let setup = runner(db, store.clone(), counted(&step)).await;
    let mut journal = leading(i64::MAX);
    tick(&setup, &mut journal).await; // fence
    tick(&setup, &mut journal).await; // copy the entry, ack, purging
    assert_eq!(job_row(db, job).await.0, "deleting.purging");
    (job, step, store)
}

fn counted(step: &Arc<Counters>) -> Vec<Box<dyn Step>> {
    vec![Box::new(Counted {
        name: "only",
        counters: step.clone(),
    })]
}

async fn set_attempts(db: &PgPool, job: Uuid, attempts: i32) {
    sqlx::query("UPDATE public.deletion_job SET attempts=$2 WHERE id=$1")
        .bind(job)
        .bind(attempts)
        .execute(db)
        .await
        .expect("attempts");
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn restart_does_not_buy_an_exhausted_job_another_try() {
    let database = Database::new().await;
    let db = &database.admin;
    let (job, step, store) = failing_purge(db).await;
    set_attempts(db, job, MAX_ATTEMPTS - 1).await;
    let mut journal = leading(i64::MAX);

    let before = runner(db, store.clone(), counted(&step)).await;
    let failed = tick(&before, &mut journal).await;
    assert_eq!(failed.failed, vec![(job, "fixture_step_unavailable")]);
    let failed_at = last_failed_at(db, job)
        .await
        .expect("the failure is stored");
    assert_eq!(job_row(db, job).await.3, MAX_ATTEMPTS);
    drop(before);

    // A new process: nothing in memory, the stored moment still holds.
    let after = runner(db, store.clone(), counted(&step)).await;
    for at in [
        Utc::now(),
        failed_at + EXHAUSTED_RETRY_AFTER - TimeDelta::minutes(1),
    ] {
        let report = after.tick(&mut journal, at).await.expect("tick");
        assert!(alerted(&report, "deletion_job_attempts_exhausted", job));
        assert!(report.exhausted_retries.is_empty());
        assert!(report.failed.is_empty());
    }
    assert_eq!(
        step.runs.load(Ordering::SeqCst),
        1,
        "no try after the restart"
    );
    assert_eq!(job_row(db, job).await.3, MAX_ATTEMPTS, "attempts unchanged");

    let next_day = failed_at + EXHAUSTED_RETRY_AFTER + TimeDelta::minutes(1);
    let retried = after.tick(&mut journal, next_day).await.expect("tick");
    assert_eq!(step.runs.load(Ordering::SeqCst), 2, "the daily try");
    assert_eq!(retried.exhausted_retries.len(), 1);
    let retry = retried.exhausted_retries[0];
    assert_eq!(
        (
            retry.job,
            retry.kind.as_str(),
            retry.attempts,
            retry.last_failed_at
        ),
        (job, "project", MAX_ATTEMPTS, Some(failed_at))
    );
    assert_eq!(job_row(db, job).await.3, MAX_ATTEMPTS + 1);
    let stamped = last_failed_at(db, job).await.expect("stamped again");
    assert!(stamped > failed_at);

    // Neither this process nor the next one tries again the same day.
    let again = runner(db, store, counted(&step)).await;
    for current in [&after, &again] {
        let report = current.tick(&mut journal, next_day).await.expect("tick");
        assert!(report.exhausted_retries.is_empty());
    }
    assert_eq!(step.runs.load(Ordering::SeqCst), 2);
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn exhausted_job_without_a_stored_failure_is_tried_once_and_stamped() {
    let database = Database::new().await;
    let db = &database.admin;
    let (job, step, store) = failing_purge(db).await;
    // A row exhausted before the column existed: attempts 5, no time.
    set_attempts(db, job, MAX_ATTEMPTS).await;
    assert_eq!(last_failed_at(db, job).await, None);
    let mut journal = leading(i64::MAX);
    let runner = runner(db, store, counted(&step)).await;

    let report = tick(&runner, &mut journal).await;
    assert_eq!(step.runs.load(Ordering::SeqCst), 1, "due at once");
    assert_eq!(report.exhausted_retries.len(), 1);
    assert_eq!(report.exhausted_retries[0].last_failed_at, None);
    assert!(last_failed_at(db, job).await.is_some(), "the try stamps it");
    assert_eq!(job_row(db, job).await.3, MAX_ATTEMPTS + 1);

    let report = tick(&runner, &mut journal).await;
    assert!(report.exhausted_retries.is_empty());
    assert_eq!(step.runs.load(Ordering::SeqCst), 1, "then once a day");
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn runner_skips_held_entities() {
    let database = Database::new().await;
    let db = &database.admin;
    let (org, site, job) = due_project_job(db).await;
    sqlx::query(
        "INSERT INTO public.registry_hold (registry_seq,kind,organization_id,project_id) \
         VALUES (nextval('public.deletion_registry_seq'),'project',$1,$2)",
    )
    .bind(org.id)
    .bind(site)
    .execute(db)
    .await
    .expect("hold");
    let store = Arc::new(Memory::default());
    let runner = runner(db, store.clone(), Vec::new()).await;

    let report = tick(&runner, &mut leading(0)).await;
    assert_eq!(report.held, vec![job]);
    assert!(report.fenced.is_empty());
    assert_eq!(job_row(db, job).await.0, "deleting.scheduled");

    sqlx::query("UPDATE public.registry_hold SET voided_at=now() WHERE project_id=$1")
        .bind(site)
        .execute(db)
        .await
        .expect("void");
    assert_eq!(tick(&runner, &mut leading(0)).await.fenced, vec![job]);
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn runner_writes_nothing_without_the_leader_lock() {
    let database = Database::new().await;
    let db = &database.admin;
    let (_, _, job) = due_project_job(db).await;
    let rows = outbox_rows(db).await;
    assert!(rows > 0);
    let store = Arc::new(Memory::default());
    let runner = runner(db, store.clone(), Vec::new()).await;

    // Another process leads: the copy may have one writer only.
    let report = tick(
        &runner,
        &mut Journal {
            leads: false,
            cursor: i64::MAX,
        },
    )
    .await;
    assert!(report.contended);
    assert_eq!(store.puts(), 0);
    assert_eq!(outbox_rows(db).await, rows);
    assert_eq!(job_row(db, job).await.0, "deleting.scheduled");
}

//! 4-07 S22: restore steps 1, 6, 10, 11a and 16 under the `cp_failover` login
//! against a live migrated control plane (`scripts/ci.sh --only integration`).
//! The steps are library calls here: the CLI adds the journal pause and the
//! `api billing-reconcile` process, whose exit code is the input of step 10.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

#[path = "../../../storage/tests/billing_schema_live/fixture.rs"]
mod fixture;
mod seed;

use chrono::{DateTime, Duration, Utc};
use fixture::Database;
use metrilark_ops::restore::cp_failover::{BillingRelease, Failover, RestoreMode};
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};

const PROVIDER_UNAVAILABLE: i32 = 75;
const RECONCILED: i32 = 0;

fn variable(key: &str) -> Option<String> {
    std::env::var(format!("METRILARK__CONTROL_DB__{key}")).ok()
}

/// The fixture's roles are its own: `cp_failover` gets the superuser's
/// password and logs in for the steps.
async fn failover(db: &PgPool) -> Failover {
    let password = variable("PASSWORD").expect("METRILARK__CONTROL_DB__PASSWORD");
    fixture::set_login_password("cp_failover").await;
    let database: String = sqlx::query_scalar("SELECT current_database()::text")
        .fetch_one(db)
        .await
        .expect("database");
    let options = PgConnectOptions::new()
        .host(&variable("HOST").unwrap_or_else(|| "127.0.0.1".to_owned()))
        .port(variable("PORT").map_or(5432, |port| port.parse().expect("port")))
        .username("cp_failover")
        .password(&password)
        .database(&database);
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .expect("cp_failover pool");
    Failover::new(pool)
}

/// Pauses released, calls released and calls dropped by one step 10.
fn counts(release: &BillingRelease) -> (u64, u64, u64) {
    (
        release.pauses_released,
        release.calls_released,
        release.calls_dropped,
    )
}

fn started_at() -> DateTime<Utc> {
    Utc::now() - Duration::minutes(5)
}

async fn verified(failover: &Failover, since: DateTime<Utc>) {
    use metrilark_ops::restore::verify::{Check, Outcome, Report};
    let mut report = Report::new(
        Check::ALL
            .map(|c| (c, Outcome::Passed(serde_json::json!({}))))
            .to_vec(),
    )
    .to_json();
    report["started_at"] = serde_json::json!(since);
    let attempt = failover.begin_verify(since).await.unwrap();
    failover
        .record_verify(attempt, &mut report)
        .await
        .expect("step 15");
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn restore_steps_1_16_pause_and_release_jobs_except_unreconciled_billing() {
    let database = Database::new().await;
    let db = &database.admin;
    let failover = failover(db).await;
    let since = started_at();

    let paused = failover
        .pause_for_restore("restore drill")
        .await
        .expect("step 1");
    assert_eq!(
        paused,
        ["all", "reports", "billing_write", "billing_timers"]
    );
    assert_eq!(
        seed::pauses(db).await,
        ["all", "billing_timers", "billing_write", "reports"]
    );
    let again = failover
        .pause_for_restore("restore drill")
        .await
        .expect("step 1 again");
    assert!(again.is_empty(), "a repeat pauses nothing new: {again:?}");

    let billing = failover
        .release_billing(PROVIDER_UNAVAILABLE)
        .await
        .expect("step 10");
    assert!(!billing.reconciled);
    seed::reconcile_event(db).await;
    let pauses = seed::pauses(db).await;
    assert!(failover.release(since, false).await.is_err());
    verified(&failover, since).await;
    let guard = failover
        .prepare_release(since)
        .await
        .expect("prepare step 16");
    assert_eq!(seed::pauses(db).await, pauses);
    drop(guard);
    let released = failover.release(since, false).await.expect("step 16");
    assert_eq!(released.released, ["all", "reports"]);
    assert_eq!(released.kept, ["billing_write", "billing_timers"]);
    assert_eq!(seed::pauses(db).await, ["billing_timers", "billing_write"]);

    use metrilark_ops::restore::cp_failover::MaintenanceJob;
    failover.pause(MaintenanceJob::All, "manual").await.unwrap();
    assert!(failover.release_committed(since).await.unwrap());
    assert!(
        !failover
            .release_committed(since - Duration::seconds(1))
            .await
            .unwrap()
    );
    let manual = seed::pauses(db).await;
    assert!(failover.begin_verify(since).await.is_err());
    let repeat = failover.prepare_release(since).await.unwrap();
    assert!(repeat.already_released());
    assert!(repeat.commit(false).await.unwrap().released.is_empty());
    assert_eq!(seed::pauses(db).await, manual);
    let steps = seed::steps(db).await;
    assert_eq!(
        steps,
        ["1", "1", "10", "15", "15", "16"],
        "every step leaves its row"
    );
    failover.close().await;
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn restore_step11a_reports_restoring() {
    let database = Database::new().await;
    let db = &database.admin;
    let failover = failover(db).await;
    let since = started_at();
    failover
        .pause_for_restore("restore drill")
        .await
        .expect("step 1");

    failover
        .open_cabinet(RestoreMode::Promote, since)
        .await
        .expect("step 11a");
    // The cabinet opens, reports keep answering 503 reports_restoring.
    assert!(seed::pauses(db).await.contains(&"reports".to_owned()));
    let details = seed::step_details(db, "11a").await;
    assert_eq!(details.len(), 1);
    assert_eq!(details[0]["result"]["mode"], "promote");
    assert_eq!(details[0]["result"]["registry_reconciled"], false);
    failover.close().await;
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn restore_step10_provider_down_billing_read_only() {
    let database = Database::new().await;
    let db = &database.admin;
    let failover = failover(db).await;
    let since = started_at();
    let owner = seed::user(db).await;
    let organization = seed::organization(db, owner).await;
    let call = seed::provider_call(db, organization, None, "cancel_now", "pending").await;
    failover
        .pause_for_restore("restore drill")
        .await
        .expect("step 1");
    failover.quarantine(since).await.expect("step 6");

    let outcome = failover
        .release_billing(PROVIDER_UNAVAILABLE)
        .await
        .expect("step 10");
    assert!(!outcome.reconciled);
    assert_eq!((outcome.pauses_released, outcome.calls_released), (0, 0));
    // Billing stays read-only: both pauses stay and the call stays held.
    let pauses = seed::pauses(db).await;
    assert!(pauses.contains(&"billing_write".to_owned()));
    assert!(pauses.contains(&"billing_timers".to_owned()));
    assert_eq!(seed::provider_state(db, call).await, "held");
    let details = seed::step_details(db, "10").await;
    assert_eq!(details[0]["result"]["exit_code"], PROVIDER_UNAVAILABLE);
    failover.close().await;
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn restore_billing_reconcile_rerun_is_idempotent() {
    let database = Database::new().await;
    let db = &database.admin;
    let failover = failover(db).await;
    let since = started_at();
    let owner = seed::user(db).await;
    let deleted = seed::organization(db, owner).await;
    let kept = seed::organization(db, owner).await;
    let deleted_job = seed::deletion_job(db, deleted, "deleted").await;
    let cancelled_job = seed::deletion_job(db, kept, "cancelled").await;
    let due = seed::provider_call(db, deleted, Some(deleted_job), "cancel_now", "pending").await;
    let stale = seed::provider_call(
        db,
        kept,
        Some(cancelled_job),
        "cancel_at_period_end",
        "pending",
    )
    .await;
    failover
        .pause_for_restore("restore drill")
        .await
        .expect("step 1");
    failover.quarantine(since).await.expect("step 6");

    let first = failover
        .release_billing(RECONCILED)
        .await
        .expect("reconcile");
    assert!(first.reconciled);
    assert_eq!(counts(&first), (2, 1, 1));
    assert_eq!(seed::provider_state(db, due).await, "pending");
    assert_eq!(seed::provider_state(db, stale).await, "failed");
    let again = failover.release_billing(RECONCILED).await.expect("rerun");
    assert!(again.reconciled);
    assert_eq!(counts(&again), (0, 0, 0));
    assert_eq!(seed::pauses(db).await, ["all", "reports"]);
    assert_eq!(seed::provider_state(db, due).await, "pending");
    failover.close().await;
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn restore_cancels_pre_restore_mail_and_quarantines_provider_outbox() {
    let database = Database::new().await;
    let db = &database.admin;
    let failover = failover(db).await;
    let since = started_at();
    let owner = seed::user(db).await;
    let organization = seed::organization(db, owner).await;
    let before = seed::letter(db, owner, "pending", since - Duration::hours(1)).await;
    let sent = seed::letter(db, owner, "sent", since - Duration::hours(1)).await;
    let after = seed::letter(db, owner, "pending", since + Duration::minutes(1)).await;
    let call = seed::provider_call(db, organization, None, "resume", "pending").await;
    let done = seed::provider_call(db, organization, None, "cancel_now", "done").await;

    let quarantined = failover.quarantine(since).await.expect("step 6");
    assert_eq!(
        (
            quarantined.letters_cancelled,
            quarantined.provider_calls_held
        ),
        (1, 1)
    );
    assert_eq!(
        seed::letter_state(db, before).await,
        ("cancelled".to_owned(), None)
    );
    assert_eq!(seed::letter_state(db, sent).await.0, "sent");
    assert_eq!(seed::letter_state(db, after).await.0, "pending");
    assert_eq!(seed::provider_state(db, call).await, "held");
    assert_eq!(seed::provider_state(db, done).await, "done");
    let again = failover.quarantine(since).await.expect("step 6 again");
    assert_eq!((again.letters_cancelled, again.provider_calls_held), (0, 0));
    failover.close().await;
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn restore_from_pitr_with_unavailable_copy_keeps_api_closed() {
    let database = Database::new().await;
    let db = &database.admin;
    let failover = failover(db).await;
    let since = started_at();
    failover
        .pause_for_restore("restore drill")
        .await
        .expect("step 1");

    let refused = failover
        .open_cabinet(RestoreMode::Pitr, since)
        .await
        .expect_err("a PITR without its registry copy stays closed");
    assert_eq!(refused.0, "registry_reconcile_missing");
    assert_eq!(
        seed::pauses(db).await,
        ["all", "billing_timers", "billing_write", "reports"]
    );
    let details = seed::step_details(db, "11a").await;
    assert_eq!(
        details[0]["result"]["refused"],
        "registry_reconcile_missing"
    );
    // Released without a reconcile, the deletion runner still waits.
    let pauses = seed::pauses(db).await;
    assert!(failover.release(since, false).await.is_err());
    verified(&failover, since).await;
    let guard = failover
        .prepare_release(since)
        .await
        .expect("prepare step 16");
    assert_eq!(seed::pauses(db).await, pauses);
    drop(guard);
    let released = failover.release(since, false).await.expect("step 16");
    assert!(released.kept.contains(&"deletion_runner"));
    assert!(
        seed::pauses(db)
            .await
            .contains(&"deletion_runner".to_owned())
    );
    failover.close().await;
}

mod owner;

#[tokio::test]
#[ignore = "requires an isolated migrated control plane"]
async fn step_16_does_not_interleave_with_a_new_verification() {
    let database = Database::new().await;
    let db = &database.admin;
    let opener = failover(db).await;
    let verifier = failover(db).await;
    let since = started_at();
    opener.pause_for_restore("restore drill").await.unwrap();
    verified(&verifier, since).await;
    let original = seed::pauses(db).await;
    let guard = opener.prepare_release(since).await.unwrap();
    let pending = verifier.begin_verify(since);
    tokio::pin!(pending);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut pending)
            .await
            .is_err()
    );
    // Simulate failure in the journal. Nothing in the control plane was
    // published and the verifier can now invalidate the previous pass.
    drop(guard);
    tokio::time::timeout(std::time::Duration::from_secs(4), &mut pending)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(seed::pauses(db).await, original);
    assert!(opener.release(since, false).await.is_err());
    assert_eq!(seed::pauses(db).await, original);
    let guard = opener
        .begin_mutation("13", serde_json::json!({}))
        .await
        .unwrap();
    let concurrent = verifier.begin_verify(since);
    tokio::pin!(concurrent);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut concurrent)
            .await
            .is_err()
    );
    guard
        .finish(serde_json::json!({"complete":true,"done":{"projects":0,"updated":0,"staging_floor":"unknown"}}))
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), &mut concurrent)
        .await
        .unwrap()
        .unwrap();
    assert!(opener.release(since, false).await.is_err());
    opener.close().await;
    verifier.close().await;
}

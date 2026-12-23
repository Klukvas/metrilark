//! 4-07 S23b: the processing cursor rollback of `restore run --step 12`
//! as the real `failover` LOGIN on a migrated journal database.
//!
//! Throwaway journal PostgreSQL (`--rm --tmpfs`), migrated by `metrilark
//! migrate-journal` and bootstrapped as a deployment does; the migrations
//! create `failover` and `journal_maint` without a password, so both get one
//! for the test only (`journal_maint` is what `restore_verify_live` needs on
//! the same database):
//!
//! ```text
//! docker run -d --rm --tmpfs /var/lib/postgresql --name metrilark-s23b-jpg \
//!   -e POSTGRES_USER=postgres -e POSTGRES_PASSWORD=throwaway -e POSTGRES_DB=journal \
//!   -p 127.0.0.1:55426:5432 postgres:18.6-bookworm
//! METRILARK__JOURNAL_MIGRATION_DB__{HOST,PORT,USER,PASSWORD}=… \
//! METRILARK__JOURNAL_MIGRATION_DB__DATABASE=journal metrilark migrate-journal
//! psql … -c "SELECT journal.bootstrap_dataset()" \
//!   -c "ALTER ROLE failover LOGIN PASSWORD 'fo'" \
//!   -c "ALTER ROLE journal_maint LOGIN PASSWORD 'jm'"
//! METRILARK_S23B_JOURNAL_ADMIN_URL=postgres://postgres:throwaway@127.0.0.1:55426/journal \
//! METRILARK_S23B_JOURNAL_FAILOVER_URL=postgres://failover:fo@127.0.0.1:55426/journal \
//!   cargo test -p metrilark-ops --test restore_cursor_rollback_live -- --ignored --test-threads=1
//! ```
//!
//! `--test-threads=1`: the cases share the cursor singleton, the maintenance
//! pause and the leader key (10601, 1), so they must not run at once.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use chrono::{DateTime, TimeZone, Utc};
use metrilark_ops::restore::clickhouse::ChRestoreError;
use metrilark_ops::restore::clickhouse::rollback::{KeepReason, Rollback};
use metrilark_ops::restore::clickhouse::rollback_run::roll_back;
use metrilark_ops::restore::journal::mirror::{pause_maintenance, resume_maintenance};
use metrilark_processing::checkpoint::PositionKind;
use metrilark_processing::{ConsumerCursor, JournalPos, RestoreOrigin, UncleanRollbackPlan};
use sqlx::postgres::PgPoolOptions;
use sqlx::{Connection, PgConnection, PgPool, Row};
use uuid::Uuid;

fn url(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} points at the throwaway journal"))
}

fn accepted() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 17, 10, 0, 0)
        .single()
        .expect("time")
}

/// The restore began after the checkpoint and before any replay.
fn started_at() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 17, 12, 0, 0)
        .single()
        .expect("time")
}

struct Journal {
    admin: PgConnection,
    failover: PgPool,
    origin: RestoreOrigin,
}

impl Journal {
    async fn open() -> Self {
        let mut admin = PgConnection::connect(&url("METRILARK_S23B_JOURNAL_ADMIN_URL"))
            .await
            .expect("admin");
        let meta = sqlx::query("SELECT dataset_id, activation_id FROM journal.journal_meta")
            .fetch_one(&mut admin)
            .await
            .expect("meta");
        let origin = RestoreOrigin {
            dataset_id: meta.get(0),
            activation_id: meta.get(1),
        };
        let failover = PgPoolOptions::new()
            .max_connections(2)
            .connect(&url("METRILARK_S23B_JOURNAL_FAILOVER_URL"))
            .await
            .expect("failover login");
        Self {
            admin,
            failover,
            origin,
        }
    }

    /// Restore step 1 as the CLI does it: the pause under `failover`.
    async fn pause(&self) {
        pause_maintenance(&self.failover, "restore s23b live")
            .await
            .expect("pause under failover");
    }

    /// The worker's end state: processed up to (400, 7), H at (500, 10).
    async fn process_up_to_h(&mut self) {
        for sql in [
            "UPDATE journal.processing_highwater SET txid = '500', seq = 10, closed_h = '490'",
            "UPDATE journal.journal_cursor SET txid = '400', seq = 7, certificate_kind = 'processed', closed_h = '390', timestamp_state = 'known', accepted_at = '2026-12-17T10:00:00Z', processed_until = '2026-12-17T10:00:00Z'",
        ] {
            sqlx::query(sql)
                .execute(&mut self.admin)
                .await
                .unwrap_or_else(|error| panic!("{sql}: {error}"));
        }
    }

    async fn cursor(&mut self) -> String {
        let row = sqlx::query(
            "SELECT txid::text, seq, certificate_kind, closed_h::text, timestamp_state, accepted_at::text, epoch FROM journal.journal_cursor",
        )
        .fetch_one(&mut self.admin)
        .await
        .expect("cursor");
        format!(
            "{:?}/{:?}/{}/{:?}/{}/{:?}/{}",
            row.get::<Option<String>, _>(0),
            row.get::<Option<i64>, _>(1),
            row.get::<String, _>(2),
            row.get::<Option<String>, _>(3),
            row.get::<String, _>(4),
            row.get::<Option<String>, _>(5),
            row.get::<i32, _>(6),
        )
    }

    fn plan(&self, position: (u64, i64)) -> UncleanRollbackPlan {
        UncleanRollbackPlan {
            dataset_id: self.origin.dataset_id,
            activation_id: self.origin.activation_id,
            stream: "journal".into(),
            journal_epoch: 1,
            position_kind: PositionKind::Known,
            journal_txid: Some(position.0),
            journal_seq: Some(position.1),
            accepted_at: Some(accepted()),
            processed_until: accepted(),
            written_at: accepted(),
        }
    }

    fn ledger(&self, position: (u64, i64)) -> ConsumerCursor {
        ConsumerCursor {
            origin: self.origin,
            position: Some(JournalPos::new(position.0, position.1)),
            accepted_at_present: false,
        }
    }
}

fn kept(outcome: &Result<Rollback, ChRestoreError>) -> Option<KeepReason> {
    match outcome {
        Ok(Rollback::Keep(reason)) => Some(*reason),
        _ => None,
    }
}

#[tokio::test]
#[ignore = "needs the throwaway journal PostgreSQL of this file's header"]
async fn restore_cursor_rollback_under_the_failover_login() {
    let mut journal = Journal::open().await;
    use metrilark_ops::restore::journal::mirror::{maintenance_resumed, resume_maintenance};
    resume_maintenance(&journal.failover).await.unwrap();
    assert!(maintenance_resumed(&journal.failover).await.unwrap());
    journal.pause().await;
    assert!(!maintenance_resumed(&journal.failover).await.unwrap());
    journal.process_up_to_h().await;
    let before = journal.cursor().await;
    assert!(before.starts_with("Some(\"400\")/Some(7)/processed/Some(\"390\")"));

    // Written: the checkpoint's position, the certificate kept on closed_h.
    let plan = journal.plan((300, 3));
    let run = roll_back(
        &journal.failover,
        &plan,
        &journal.ledger((350, 1)),
        started_at(),
    )
    .await;
    assert!(
        matches!(run.outcome, Ok(Rollback::Write(_))),
        "{:?}",
        run.outcome
    );
    let written = journal.cursor().await;
    assert_eq!(
        written,
        "Some(\"300\")/Some(3)/processed/Some(\"390\")/known/Some(\"2026-12-17 10:00:00+00\")/1"
    );

    // Idempotent: the same restore again leaves the row as it is.
    let again = roll_back(
        &journal.failover,
        &plan,
        &journal.ledger((350, 1)),
        started_at(),
    )
    .await;
    assert_eq!(kept(&again.outcome), Some(KeepReason::AtTarget));
    assert_eq!(journal.cursor().await, written);

    // Never lifted: a later checkpoint finds the cursor below it and keeps it.
    let later = roll_back(
        &journal.failover,
        &journal.plan((450, 1)),
        &journal.ledger((450, 1)),
        started_at(),
    )
    .await;
    assert_eq!(kept(&later.outcome), Some(KeepReason::BelowTarget));
    assert_eq!(journal.cursor().await, written);
}

#[tokio::test]
#[ignore = "needs the throwaway journal PostgreSQL of this file's header"]
async fn restore_cursor_rollback_refuses_while_another_session_leads() {
    let mut journal = Journal::open().await;
    journal.pause().await;
    journal.process_up_to_h().await;
    let before = journal.cursor().await;

    // The worker's own key (10601, 1), held on a session of its own.
    let mut worker = PgConnection::connect(&url("METRILARK_S23B_JOURNAL_ADMIN_URL"))
        .await
        .expect("worker stand-in");
    let held: bool = sqlx::query("SELECT pg_try_advisory_lock(10601, 1)")
        .fetch_one(&mut worker)
        .await
        .expect("lock")
        .get(0);
    assert!(held);

    let plan = journal.plan((300, 3));
    let refused = roll_back(
        &journal.failover,
        &plan,
        &journal.ledger((350, 1)),
        started_at(),
    )
    .await;
    assert!(
        matches!(
            refused.outcome,
            Err(ChRestoreError::Refused("restore_worker_running"))
        ),
        "{:?}",
        refused.outcome
    );
    assert_eq!(
        journal.cursor().await,
        before,
        "a refused rollback writes nothing"
    );

    worker.close().await.expect("worker gone");
    // The key is the session's: once it is gone the rollback goes through.
    let free = roll_back(
        &journal.failover,
        &plan,
        &journal.ledger((350, 1)),
        started_at(),
    )
    .await;
    assert!(
        matches!(free.outcome, Ok(Rollback::Write(_))),
        "{:?}",
        free.outcome
    );
}

#[tokio::test]
#[ignore = "needs the throwaway journal PostgreSQL of this file's header"]
async fn restore_cursor_rollback_stays_inside_the_granted_columns() {
    let mut journal = Journal::open().await;
    journal.pause().await;
    journal.process_up_to_h().await;

    // A journal the checkpoint does not come from is a refusal, not a write.
    let mut foreign = journal.plan((300, 3));
    foreign.activation_id = Uuid::from_u128(7);
    let before = journal.cursor().await;
    let run = roll_back(
        &journal.failover,
        &foreign,
        &journal.ledger((350, 1)),
        started_at(),
    )
    .await;
    assert!(
        matches!(
            run.outcome,
            Err(ChRestoreError::Refused("restore_cut_unavailable"))
        ),
        "{:?}",
        run.outcome
    );
    assert_eq!(journal.cursor().await, before);

    // The grant is column-level: the cycle evidence stays the worker's.
    let denied = sqlx::query("UPDATE journal.journal_cursor SET input_sha256 = NULL")
        .execute(&journal.failover)
        .await
        .expect_err("input_sha256 is not granted to failover");
    assert_eq!(
        denied
            .as_database_error()
            .and_then(|error| error.code())
            .as_deref(),
        Some("42501")
    );
}

#[tokio::test]
#[ignore = "needs the throwaway journal PostgreSQL of this file's header"]
async fn restore_cursor_rollback_refuses_without_the_maintenance_pause() {
    let mut journal = Journal::open().await;
    resume_maintenance(&journal.failover)
        .await
        .expect("resume under failover");
    journal.process_up_to_h().await;
    let before = journal.cursor().await;

    // Cleanup could still detach by the old cursor: no write at all.
    let plan = journal.plan((300, 3));
    let refused = roll_back(
        &journal.failover,
        &plan,
        &journal.ledger((350, 1)),
        started_at(),
    )
    .await;
    assert!(
        matches!(
            refused.outcome,
            Err(ChRestoreError::Refused("journal_maintenance_not_paused"))
        ),
        "{:?}",
        refused.outcome
    );
    assert_eq!(
        journal.cursor().await,
        before,
        "a refused rollback writes nothing"
    );

    // A later checkpoint would leave the cursor untouched, but that cannot
    // certify a completed before-replay while the journal is unpaused.
    let kept = roll_back(
        &journal.failover,
        &journal.plan((450, 1)),
        &journal.ledger((450, 1)),
        started_at(),
    )
    .await;
    assert!(matches!(
        kept.outcome,
        Err(ChRestoreError::Refused("journal_maintenance_not_paused"))
    ));

    // The key went with the session: once paused, the same call goes through.
    journal.pause().await;
    let paused = roll_back(
        &journal.failover,
        &plan,
        &journal.ledger((350, 1)),
        started_at(),
    )
    .await;
    assert!(
        matches!(paused.outcome, Ok(Rollback::Write(_))),
        "{:?}",
        paused.outcome
    );
}

#[tokio::test]
#[ignore = "needs the throwaway journal PostgreSQL of this file's header"]
async fn restore_cursor_rollback_ignores_the_live_watermark() {
    let mut journal = Journal::open().await;
    journal.pause().await;
    journal.process_up_to_h().await;
    // The journal is not restored: the worker ran until step 1, so its
    // watermark is past the restore's start before any rollback. Whether a
    // replay already happened is the audit check of the CLI, not this.
    sqlx::query("UPDATE journal.journal_cursor SET processed_until = '2026-12-17T12:30:00Z'")
        .execute(&mut journal.admin)
        .await
        .expect("live watermark");
    let plan = journal.plan((300, 3));
    let first = roll_back(
        &journal.failover,
        &plan,
        &journal.ledger((350, 1)),
        started_at(),
    )
    .await;
    assert!(
        matches!(first.outcome, Ok(Rollback::Write(_))),
        "{:?}",
        first.outcome
    );
    let written = journal.cursor().await;
    assert!(written.starts_with("Some(\"300\")/Some(3)/"), "{written}");

    // A crash after the write leaves no complete before_replay row: the
    // rerun gets through the audit check and finds its own write.
    let rerun = roll_back(
        &journal.failover,
        &plan,
        &journal.ledger((350, 1)),
        started_at(),
    )
    .await;
    assert_eq!(kept(&rerun.outcome), Some(KeepReason::AtTarget));
    assert_eq!(journal.cursor().await, written);
}

#[tokio::test]
#[ignore = "needs the throwaway journal PostgreSQL of this file's header"]
async fn restore_cursor_rollback_cannot_manufacture_replay_evidence() {
    let mut journal = Journal::open().await;
    journal.pause().await;
    journal.process_up_to_h().await;
    let before = journal.cursor().await;
    let mut copy = journal.plan((300, 3));
    copy.processed_until = started_at();
    let run = roll_back(
        &journal.failover,
        &copy,
        &journal.ledger((350, 1)),
        started_at(),
    )
    .await;
    assert!(matches!(
        run.outcome,
        Err(ChRestoreError::Refused("checkpoint_after_restore_start"))
    ));
    assert_eq!(journal.cursor().await, before);
}

#[tokio::test]
#[ignore = "needs the throwaway journal PostgreSQL of this file's header"]
async fn restore_cursor_rollback_cannot_overwrite_an_intervening_cursor_change() {
    use metrilark_ops::restore::clickhouse::rollback::plan_rollback;
    use metrilark_ops::restore::journal::rollback::{CursorLead, RollbackError};
    let mut journal = Journal::open().await;
    journal.pause().await;
    journal.process_up_to_h().await;
    let mut lead = CursorLead::take(&journal.failover).await.expect("leader");
    let facts = lead.facts().await.expect("facts");
    let rollback =
        plan_rollback(&journal.plan((300, 3)), &journal.ledger((350, 1)), &facts).expect("plan");
    let Rollback::Write(target) = rollback else {
        panic!("expected a write")
    };
    sqlx::query("UPDATE journal.journal_cursor SET txid = '200', seq = 2 WHERE singleton")
        .execute(&mut journal.admin)
        .await
        .expect("another restore");
    let intervening = journal.cursor().await;
    assert!(matches!(
        lead.apply(&facts, &target).await,
        Err(RollbackError::FactsChanged)
    ));
    lead.release().await;
    assert_eq!(journal.cursor().await, intervening);
}

/// Cleanup's staged event hour as `cleanup_stage_event` leaves it, made by
/// the admin login: the real staging needs a full cleanup bound (ancestry,
/// sampler cursor, aged ledger history) that this journal does not have.
async fn stage_hour(admin: &mut PgConnection) {
    for sql in [
        "CREATE TABLE journal_part.event_detaching PARTITION OF journal.event FOR VALUES FROM ('2026-12-17 09:00:00+00') TO ('2026-12-17 10:00:00+00')",
        "COMMENT ON TABLE journal_part.event_detaching IS '2026-12-17 09:00:00'",
    ] {
        sqlx::query(sql)
            .execute(&mut *admin)
            .await
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
}

#[tokio::test]
#[ignore = "needs the throwaway journal PostgreSQL of this file's header"]
async fn restore_cursor_rollback_refuses_while_cleanup_holds_a_staged_hour() {
    let mut journal = Journal::open().await;
    journal.pause().await;
    journal.process_up_to_h().await;
    let before = journal.cursor().await;
    let plan = journal.plan((300, 3));
    stage_hour(&mut journal.admin).await;

    // Attached and renamed (staged, the detach not yet run), then detached
    // (the drop answered `paused`): the same refusal, nothing written.
    for detach in [
        None,
        Some("ALTER TABLE journal.event DETACH PARTITION journal_part.event_detaching"),
    ] {
        if let Some(sql) = detach {
            sqlx::query(sql)
                .execute(&mut journal.admin)
                .await
                .expect("detach");
        }
        let refused = roll_back(
            &journal.failover,
            &plan,
            &journal.ledger((350, 1)),
            started_at(),
        )
        .await;
        assert!(
            matches!(
                refused.outcome,
                Err(ChRestoreError::Refused("journal_cleanup_staged"))
            ),
            "{:?}",
            refused.outcome
        );
        assert_eq!(journal.cursor().await, before, "a refusal writes nothing");
    }

    // Once the hour is gone (dropped, or attached back under its own name by
    // the schema owner), the same rollback writes.
    sqlx::query("DROP TABLE journal_part.event_detaching")
        .execute(&mut journal.admin)
        .await
        .expect("drop");
    let written = roll_back(
        &journal.failover,
        &plan,
        &journal.ledger((350, 1)),
        started_at(),
    )
    .await;
    assert!(
        matches!(written.outcome, Ok(Rollback::Write(_))),
        "{:?}",
        written.outcome
    );
}

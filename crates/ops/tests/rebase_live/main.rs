//! 4-07 S12: the restore entrypoint against a live migrated control plane
//! (`scripts/ci.sh --only integration`) under the real `cp_failover` login:
//! ancestry → rebase → `ledger_set_epoch` → readback, its exact retry, and
//! the refusals that leave the cursor as it was. With journal-pg as well,
//! the full `restore_ledger` entrypoint and its journal mirror.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

#[path = "../../../storage/tests/billing_schema_live/fixture.rs"]
mod fixture;
mod journal;
mod reservation;

use chrono::Utc;
use fixture::Database;
use journal::Journal;
use metrilark_metering::restore_position::{
    FrozenCutView, JournalPos, ProofCapture, RestoreOrigin, RestorePositionError, SuffixCoverage,
    VerifiedCut,
};
use metrilark_ops::restore::core::rebase::{
    AncestryReceipt, LedgerRebase, RebaseError, RestoreLedgerError, rebase_ledger, restore_ledger,
};
use metrilark_ops::restore::cp_failover::{Failover, FailoverError};
use metrilark_ops::restore::journal::mirror::MirrorError;
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use uuid::Uuid;

const DATASET: u128 = 0x51;
const PARENT: u128 = 0x52;
const CHILD: u128 = 0x53;

fn variable(key: &str) -> Option<String> {
    std::env::var(format!("METRILARK__CONTROL_DB__{key}")).ok()
}

fn origin(activation: u128) -> RestoreOrigin {
    RestoreOrigin {
        dataset_id: Uuid::from_u128(DATASET),
        activation_id: Uuid::from_u128(activation),
    }
}

/// The fixture's roles are its own: `cp_failover` gets the superuser's
/// password for the test and logs in for real, so `session_user` is checked.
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

/// The ledger cursor of a restored copy: parent activation, epoch 1, sealed.
async fn cursor_at(db: &PgPool, activation: u128, at: i64) {
    for sql in [
        "UPDATE public.ledger_cursor SET ordinary_rebase_operation_id=NULL WHERE epoch>=0",
        "DELETE FROM public.ledger_rebase_operation",
        "DELETE FROM public.ledger_cursor",
    ] {
        sqlx::query(sql).execute(db).await.expect(sql);
    }
    sqlx::query(
        "INSERT INTO public.ledger_cursor (dataset_id,activation_id,epoch,txid,seq,sealed_until) VALUES ($1,$2,1,$3,$3,'2026-01-01 11:00:00+00')",
    )
    .bind(Uuid::from_u128(DATASET))
    .bind(Uuid::from_u128(activation))
    .bind(at)
    .execute(db)
    .await
    .expect("ledger cursor");
}

async fn cursor(db: &PgPool) -> String {
    sqlx::query_scalar(
        "SELECT concat_ws(',',activation_id::text,epoch,txid,seq,sealed_until::text) FROM public.ledger_cursor",
    )
    .fetch_one(db)
    .await
    .expect("cursor")
}

async fn count(db: &PgPool, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(db).await.expect(sql)
}

fn request(operation: u128, receipt_sha256: [u8; 32]) -> LedgerRebase {
    let cut = FrozenCutView {
        parent: origin(PARENT),
        child: origin(CHILD),
        certified: JournalPos::new(90, 90),
        suffix: vec![JournalPos::new(110, 110)],
    };
    let proof = ProofCapture::Complete {
        body_bytes: 64,
        rows: 1,
    };
    LedgerRebase {
        operation_id: Uuid::from_u128(operation),
        cut: VerifiedCut::verify(cut, SuffixCoverage::Complete, proof).expect("cut"),
        ancestry: Some(AncestryReceipt {
            id: Uuid::from_u128(0xa1),
            sha256: receipt_sha256,
        }),
        target_epoch: 2,
    }
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn restore_entrypoint_rebases_ledger_under_cp_failover() {
    let database = Database::new().await;
    let db = &database.admin;
    let failover = failover(db).await;
    cursor_at(db, PARENT, 150).await;
    let before = cursor(db).await;

    // p150 lost above S110 → 110 on the child, epoch 2, seal untouched.
    let rebased = rebase_ledger(&failover, &request(1, [0xab; 32]))
        .await
        .expect("rebase");
    assert_eq!(rebased.origin(), origin(CHILD));
    assert_eq!(
        (rebased.epoch(), rebased.position()),
        (2, Some(JournalPos::new(110, 110)))
    );
    let after = cursor(db).await;
    assert!(
        after.starts_with(&format!("{},2,110,110,", Uuid::from_u128(CHILD))),
        "{after}"
    );
    assert_eq!(after.rsplit(',').next(), before.rsplit(',').next());

    // The exact retry after a lost answer writes nothing new.
    let again = rebase_ledger(&failover, &request(1, [0xab; 32]))
        .await
        .expect("retry");
    assert_eq!(again, rebased);
    assert_eq!(
        count(db, "SELECT count(*) FROM public.ledger_rebase_operation").await,
        1
    );
    assert_eq!(
        count(
            db,
            "SELECT count(*) FROM public.operator_event WHERE action='ledger.set_epoch'"
        )
        .await,
        1
    );

    // The same operation with another receipt is a conflict, not a retry.
    let conflict = rebase_ledger(&failover, &request(1, [0xcd; 32])).await;
    assert_eq!(
        conflict,
        Err(RebaseError::Failover(FailoverError("db_constraint")))
    );
    assert_eq!(cursor(db).await, after);
    failover.close().await;
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn restore_entrypoint_refusals_leave_the_cursor() {
    let database = Database::new().await;
    let db = &database.admin;
    let failover = failover(db).await;

    // p < C keeps its position; only the origin and the epoch move.
    cursor_at(db, PARENT, 80).await;
    let kept = rebase_ledger(&failover, &request(2, [0xab; 32]))
        .await
        .expect("p < C");
    assert_eq!(kept.position(), Some(JournalPos::new(80, 80)));

    // A cursor of another activation is no source: CLOSED, nothing written.
    cursor_at(db, 0x99, 150).await;
    let foreign = cursor(db).await;
    let refused = rebase_ledger(&failover, &request(3, [0xab; 32])).await;
    assert_eq!(
        refused,
        Err(RebaseError::Position(RestorePositionError::OriginClosed))
    );
    assert_eq!(cursor(db).await, foreign);

    // A bare restore floor never reaches the CAS.
    let mut floor = request(4, [0xab; 32]);
    floor.ancestry = None;
    assert_eq!(
        rebase_ledger(&failover, &floor).await,
        Err(RebaseError::Position(
            RestorePositionError::RestoreFloorNotCertificate
        ))
    );
    assert_eq!(
        count(db, "SELECT count(*) FROM public.ledger_rebase_operation").await,
        0
    );
    assert_eq!(cursor(db).await, foreign);
    failover.close().await;
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL and journal-pg (METRILARK_E3_ADMIN_URL)"]
async fn restore_entrypoint_mirrors_the_rebased_cursor_on_journal() {
    let database = Database::new().await;
    let db = &database.admin;
    let failover = failover(db).await;
    let journal = Journal::open().await;
    cursor_at(db, PARENT, 150).await;
    journal
        .mirror_parent(Uuid::from_u128(DATASET), Uuid::from_u128(PARENT))
        .await;

    // Without the maintenance pause nothing is written, not even the CAS.
    journal.pause(false).await;
    let before = cursor(db).await;
    let unpaused = restore_ledger(
        &failover,
        &journal.failover,
        &request(5, [0xab; 32]),
        Utc::now(),
    )
    .await;
    assert!(matches!(
        unpaused,
        Err(RestoreLedgerError::Mirror(
            MirrorError::MaintenanceNotPaused
        ))
    ));
    assert_eq!(cursor(db).await, before);
    journal.pause(true).await;

    // CP rebase first, then the journal mirror as `failover`: the child
    // cursor replaces the singleton and the parent history is gone.
    let rebased = restore_ledger(
        &failover,
        &journal.failover,
        &request(5, [0xab; 32]),
        Utc::now(),
    )
    .await
    .expect("restore");
    let expected = format!("{},2,110,110", Uuid::from_u128(CHILD));
    assert_eq!(journal.position().await, expected);
    assert_eq!(journal.history_rows().await, 0);

    // A retry after a lost answer replays the CAS and writes the same mirror.
    let again = restore_ledger(
        &failover,
        &journal.failover,
        &request(5, [0xab; 32]),
        Utc::now(),
    )
    .await
    .expect("retry");
    assert_eq!(again, rebased);
    assert_eq!(journal.position().await, expected);
    assert_eq!(journal.history_rows().await, 0);

    // A refused rebase never reaches the mirror.
    journal
        .mirror_parent(Uuid::from_u128(DATASET), Uuid::from_u128(PARENT))
        .await;
    let mut floor = request(6, [0xab; 32]);
    floor.ancestry = None;
    assert!(
        restore_ledger(&failover, &journal.failover, &floor, Utc::now())
            .await
            .is_err()
    );
    assert_eq!(journal.history_rows().await, 2);
    journal.pause(false).await;
    journal.close().await;
    failover.close().await;
}

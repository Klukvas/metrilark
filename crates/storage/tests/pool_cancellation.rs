//! A `begin` cancelled mid-flight must not hand the next borrower a connection
//! that is still inside the abandoned transaction.
//!
//! sqlx-postgres 0.9.0 raised the transaction depth only after the BEGIN round
//! trip, so a cancelled `begin` left the server in a transaction that no guard
//! rolled back. The next `begin_with` of `usage` then failed with 25001 and the
//! connection answered 25P02 (readiness included) until it was recycled.
//!
//! Needs the compose services: `scripts/ci.sh --only integration`.

use std::future::{Future, poll_fn};
use std::pin::pin;
use std::task::Poll;

use metrilark_core::config::Settings;
use metrilark_core::health::Probe;
use metrilark_storage::postgres::{self, PostgresProbe};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;

/// Enough rounds for the cancellation to land between sending BEGIN and its
/// reply at least once, while the whole test stays well under a second.
const ATTEMPTS: usize = 50;

/// The statement `PgTenancy::usage` opens its snapshot with.
const USAGE_BEGIN: &str = "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY";

/// One connection, so every round reuses the connection the cancelled
/// `begin` held. No ping before acquire: the first poll of `begin` should
/// reach the BEGIN round trip rather than stop at the ping.
async fn single_connection_pool() -> PgPool {
    let settings = Settings::load().expect("valid settings from the environment");
    let options =
        postgres::connect_options(&settings.control_db, "control_db").expect("connect options");
    PgPoolOptions::new()
        .max_connections(1)
        .test_before_acquire(false)
        .connect_with(options)
        .await
        .expect("control_db pool")
}

/// Polls `begin` once and drops it. Returns whether it was still pending,
/// i.e. whether the cancellation landed.
async fn cancel_begin_after_first_poll(pool: &PgPool) -> bool {
    let mut begin = pin!(pool.begin());
    let first = poll_fn(|context| Poll::Ready(begin.as_mut().poll(context))).await;
    match first {
        Poll::Pending => true,
        Poll::Ready(transaction) => {
            drop(transaction.expect("begin"));
            false
        }
    }
}

async fn assert_connection_is_clean(pool: &PgPool, attempt: usize) {
    sqlx::query("SELECT 1")
        .execute(pool)
        .await
        .unwrap_or_else(|error| panic!("attempt {attempt}: SELECT 1: {error}"));

    let mut transaction = pool
        .begin_with(USAGE_BEGIN)
        .await
        .unwrap_or_else(|error| panic!("attempt {attempt}: usage begin: {error}"));
    sqlx::query("SELECT 1")
        .execute(&mut *transaction)
        .await
        .unwrap_or_else(|error| panic!("attempt {attempt}: read in usage snapshot: {error}"));
    transaction
        .commit()
        .await
        .unwrap_or_else(|error| panic!("attempt {attempt}: usage commit: {error}"));

    PostgresProbe::new("control_db", pool.clone())
        .check()
        .await
        .unwrap_or_else(|error| panic!("attempt {attempt}: readiness probe: {error}"));
}

#[tokio::test]
#[ignore = "needs the compose services; scripts/ci.sh --only integration"]
async fn cancelled_begin_leaves_no_transaction_for_the_next_borrower() {
    let pool = single_connection_pool().await;
    let mut cancelled = 0;
    for attempt in 0..ATTEMPTS {
        if cancel_begin_after_first_poll(&pool).await {
            cancelled += 1;
        }
        assert_connection_is_clean(&pool, attempt).await;
    }
    assert!(
        cancelled > 0,
        "no begin was cancelled mid-flight in {ATTEMPTS} attempts"
    );
}

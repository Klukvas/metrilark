//! Review 3-07 S5–S7 M3: the processing leader lock never goes back to the
//! pool. Before, a tick took the lock on a pooled `worker_reader` connection
//! and returned it with the lock; the next tick or the day builder, handed
//! the pool's other connection, saw `Contended` from its own process.

use crate::journal_pg_fixture::role_pool;
use crate::require_s4_journal;
use metrilark_processing::{LeaderError, LeaderSession, processing_leader_try};

/// A unit of leader work as the cycle and the builder do it.
async fn lead(session: &LeaderSession, unit: &str) -> Result<(), LeaderError> {
    let mut turn = session
        .turn()
        .await
        .unwrap_or_else(|e| panic!("{unit}: leader session: {e}"));
    processing_leader_try(turn.connection()).await
}

#[tokio::test]
#[ignore = "needs METRILARK_S4_JOURNAL_*; journal-schema"]
async fn leader_session_keeps_the_lock_across_ticks_and_the_builder() {
    require_s4_journal();
    let pool = role_pool("worker_reader", 2).await;
    let process = LeaderSession::new(pool.clone());

    lead(&process, "tick 1").await.expect("tick 1 leads");
    // The pool's connections stay busy with other work between ticks.
    let busy = pool.acquire().await.expect("pooled connection");
    lead(&process, "tick 2").await.expect("tick 2 leads");
    lead(&process, "builder after a tick")
        .await
        .expect("the builder after a worker tick is not Contended");
    drop(busy);

    // No pooled connection holds the lock: each one is a foreign session.
    let mut pooled = pool.acquire().await.expect("pooled connection");
    assert!(
        matches!(
            processing_leader_try(&mut pooled).await,
            Err(LeaderError::Contended)
        ),
        "a pooled connection must not carry the leader lock"
    );
    drop(pooled);

    // Another process stays out while this one leads.
    let other = LeaderSession::new(role_pool("worker_reader", 2).await);
    assert!(
        matches!(
            lead(&other, "other process").await,
            Err(LeaderError::Contended)
        ),
        "a second process must see Contended"
    );
    lead(&process, "tick 3").await.expect("tick 3 still leads");
}

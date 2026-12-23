//! Processing leader lock `(10601, 1)` via `journal.processing_leader_try`.

use sqlx::PgConnection;
use sqlx::PgPool;
use sqlx::Row;
use std::sync::Arc;
use thiserror::Error;
use tokio::sync::{Mutex, MutexGuard};

#[derive(Debug, Error)]
pub enum LeaderError {
    #[error("processing leader lock is held by another session")]
    Contended,
    #[error("journal leader sql: {0}")]
    Sql(#[from] sqlx::Error),
}

/// Take the session advisory lock used by `journal.commit_processing`.
pub async fn processing_leader_try(conn: &mut PgConnection) -> Result<(), LeaderError> {
    let row = sqlx::query("SELECT journal.processing_leader_try()")
        .fetch_one(&mut *conn)
        .await?;
    let led: bool = row.try_get(0)?;
    if led {
        Ok(())
    } else {
        Err(LeaderError::Contended)
    }
}

/// `journal_cursor.registry_seq`: every batch the cursor passed was filtered
/// with at least this registry prefix (ADR-0007 п. 5, `fence_ack` condition 1).
pub async fn cursor_registry_seq(conn: &mut PgConnection) -> Result<i64, LeaderError> {
    let row = sqlx::query("SELECT c.registry_seq FROM journal.journal_cursor c")
        .fetch_one(&mut *conn)
        .await?;
    Ok(row.try_get(0)?)
}

/// The one `worker_reader` session of a process that takes the processing
/// leader lock, shared by the processing cycle and the day builder.
///
/// The lock is per session and has no release for `worker_reader` (ADR-0001,
/// keys of class 10601): taken on a pooled connection, it went back to the
/// pool with it, and the next tick or the builder, handed the pool's other
/// connection, saw `Contended` (review 3-07 S5–S7 M3). Here the session is
/// detached from the pool and kept: units of leader work (a cycle, a day's
/// REPLACE) take turns on it through the mutex, the lock stays with the
/// process, and another process stays `Contended` until this one ends.
#[derive(Clone)]
pub struct LeaderSession {
    pool: PgPool,
    session: Arc<Mutex<Option<PgConnection>>>,
}

impl std::fmt::Debug for LeaderSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LeaderSession").finish_non_exhaustive()
    }
}

/// One unit of leader work on the session.
pub struct LeaderTurn<'a> {
    session: MutexGuard<'a, Option<PgConnection>>,
}

impl std::fmt::Debug for LeaderTurn<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LeaderTurn").finish_non_exhaustive()
    }
}

impl LeaderSession {
    /// `pool` is the `worker_reader` pool; its connections are never leaders.
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            session: Arc::new(Mutex::new(None)),
        }
    }

    /// Waits for the session, opening it (from the pool, detached) if a
    /// discarded turn or the start left none.
    pub async fn turn(&self) -> Result<LeaderTurn<'_>, sqlx::Error> {
        let mut session = self.session.lock().await;
        if session.is_none() {
            *session = Some(self.pool.acquire().await?.detach());
        }
        Ok(LeaderTurn { session })
    }
}

impl LeaderTurn<'_> {
    /// The session's connection.
    pub fn connection(&mut self) -> &mut PgConnection {
        self.session
            .as_mut()
            .expect("a turn always holds an open session")
    }

    /// Ends the session after a failed unit: its state (transaction, lock)
    /// is unknown, so it is dropped, which ends the backend and frees the
    /// lock; the next turn opens a new one.
    pub fn discard(mut self) {
        self.session.take();
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn leader_try_sql_is_the_helper_not_pg_advisory_lock() {
        let src = include_str!("leader.rs");
        let code = src.split("#[cfg(test)]").next().expect("code");
        assert!(code.contains("journal.processing_leader_try()"));
        assert!(!code.contains("pg_advisory_lock"));
    }
}

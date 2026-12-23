//! `fence_ack` (ADR-0007 п. 5): the journal cursor passed the job's registry
//! entries, and the runner holds the processing leader lock, so no batch or
//! day build started with an older registry is still in flight. The ack
//! moment is ClickHouse's clock: the zombie-INSERT wait before a mutation
//! compares it with ClickHouse only.
use super::ch::{MaintClient, MaintError};
use crate::journal::{LeaderError, LeaderTurn, cursor_registry_seq, processing_leader_try};
use chrono::{DateTime, Utc};
use std::future::Future;

/// The journal side of the runner: the leader lock and the cursor it guards.
pub trait JournalSide: Send {
    /// Takes, or confirms, the processing leader lock on this session; false
    /// when another process leads. Called before every write of the cycle.
    fn lead(&mut self) -> impl Future<Output = Result<bool, LeaderError>> + Send;
    fn cursor_registry_seq(&mut self) -> impl Future<Output = Result<i64, LeaderError>> + Send;
}

impl JournalSide for LeaderTurn<'_> {
    async fn lead(&mut self) -> Result<bool, LeaderError> {
        match processing_leader_try(self.connection()).await {
            Ok(()) => Ok(true),
            Err(LeaderError::Contended) => Ok(false),
            Err(error) => Err(error),
        }
    }

    async fn cursor_registry_seq(&mut self) -> Result<i64, LeaderError> {
        cursor_registry_seq(self.connection()).await
    }
}

/// The clock the ack moment is taken on.
pub trait AckClock: Send + Sync {
    fn now(&self) -> impl Future<Output = Result<DateTime<Utc>, MaintError>> + Send;
}

impl AckClock for MaintClient {
    async fn now(&self) -> Result<DateTime<Utc>, MaintError> {
        MaintClient::now(self).await
    }
}

/// Condition 1: every entry of the job is at or below the cursor's number.
/// A job without entries is never acked (its fence did not happen).
pub fn cursor_passed(cursor: i64, entries: &[i64]) -> bool {
    entries.iter().max().is_some_and(|last| cursor >= *last)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cursor_must_reach_the_last_entry() {
        assert!(!cursor_passed(10, &[]));
        assert!(!cursor_passed(10, &[7, 11]));
        assert!(cursor_passed(11, &[7, 11]));
        assert!(cursor_passed(12, &[11]));
    }
}

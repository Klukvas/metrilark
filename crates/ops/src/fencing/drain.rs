//! Drain of every SQL writer before promotion (ADR-0001 §4 step 3): the
//! applications that write to the journal stop, the pools close, and a
//! readback shows no writer session left. Cached server sessions end with
//! the processes and pools that hold them; the `failover` login has no
//! `pg_signal_backend` and gets none (decision 2026-12-17 (4)).

use std::future::Future;

use super::{Deadlines, Stopped};
use crate::restore::core::promote_actor::DrainReceipt;
use uuid::Uuid;

/// Why the application side gave no answer to rely on. Static codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WritersError {
    Unavailable(&'static str),
    Refused(&'static str),
}

/// The applications and pools of both nodes (Compose on the hosts).
pub trait Writers {
    /// Stop every application that writes to the journal (ingest, worker,
    /// salt-rotator, api); idempotent.
    fn stop_applications(
        &mut self,
        operation: Uuid,
    ) -> impl Future<Output = Result<(), WritersError>> + Send;
    /// Close the connection pools, which ends their cached sessions.
    fn close_pools(
        &mut self,
        operation: Uuid,
    ) -> impl Future<Output = Result<(), WritersError>> + Send;
    /// Writer sessions still connected to a journal node that can take
    /// writes. The old writer's node, fenced for this operation, counts as
    /// zero when it cannot be reached: its WireGuard peer is gone, so none
    /// of its sessions reaches the candidate. An unreachable node that is
    /// not fenced is `Unavailable`, never zero.
    fn writer_sessions(&mut self) -> impl Future<Output = Result<u32, WritersError>> + Send;
}

/// Stops applications, then pools, and proves nothing writes any more.
/// Each step has its deadline; past it the same operation runs again.
pub async fn drain(
    writers: &mut impl Writers,
    operation: Uuid,
    deadlines: &Deadlines,
) -> Result<DrainReceipt, Stopped> {
    within(deadlines, writers.stop_applications(operation)).await?;
    within(deadlines, writers.close_pools(operation)).await?;
    if within(deadlines, writers.writer_sessions()).await? != 0 {
        // Not drained yet, nothing promoted: the same operation runs again.
        return Err(Stopped::Retry("writer_sessions_left"));
    }
    Ok(DrainReceipt { operation })
}

async fn within<T>(
    deadlines: &Deadlines,
    step: impl Future<Output = Result<T, WritersError>>,
) -> Result<T, Stopped> {
    tokio::time::timeout(deadlines.drain_step, step)
        .await
        .map_err(|_| Stopped::Retry("drain_timeout"))?
        .map_err(stopped)
}

fn stopped(error: WritersError) -> Stopped {
    match error {
        WritersError::Unavailable(code) => Stopped::Retry(code),
        WritersError::Refused(code) => Stopped::Closed(code),
    }
}

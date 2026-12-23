//! A pooled connection that is physically discarded unless explicitly released.
//!
//! Only a connection whose last statement completed cleanly (idle, outside a
//! transaction) goes back to the pool. Every other end — error, timeout,
//! dropped future, unknown COMMIT — detaches it from the pool and drops the
//! socket: no Terminate, no CancelRequest, no later reuse. A backend still
//! waiting for SyncRep keeps waiting server-side; no ACK path remains.
use sqlx::pool::PoolConnection;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) struct Lease {
    connection: Option<PoolConnection<sqlx::Postgres>>,
    discarded: Arc<AtomicU64>,
}

impl Lease {
    pub(crate) fn new(
        connection: PoolConnection<sqlx::Postgres>,
        discarded: Arc<AtomicU64>,
    ) -> Self {
        Self {
            connection: Some(connection),
            discarded,
        }
    }

    /// The live pooled connection; present until release or drop.
    pub(crate) fn connection(&mut self) -> &mut PoolConnection<sqlx::Postgres> {
        // Invariant: `connection` is taken only by `release` (consumes self) and `drop`.
        self.connection
            .as_mut()
            .unwrap_or_else(|| unreachable!("lease connection is present until release"))
    }

    /// Session-level refusal: never reused. Graceful Terminate within `bound`;
    /// a late or failed close is dropped, which closes the socket anyway.
    pub(crate) async fn close(mut self, bound: std::time::Duration) {
        if let Some(connection) = self.connection.take() {
            self.discarded.fetch_add(1, Ordering::SeqCst);
            // Either outcome leaves no connection in the pool; nothing to report.
            drop(tokio::time::timeout(bound, connection.close()).await);
        }
    }

    /// Clean end: the connection is idle outside a transaction and may be reused.
    pub(crate) fn release(mut self) {
        drop(self.connection.take());
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(connection) = self.connection.take() {
            // detach() removes it from the pool; dropping the raw connection
            // closes the socket immediately.
            drop(connection.detach());
            self.discarded.fetch_add(1, Ordering::SeqCst);
        }
    }
}

impl std::fmt::Debug for Lease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lease")
            .field("live", &self.connection.is_some())
            .finish()
    }
}

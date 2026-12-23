//! Background refresh of hot records and retries of paused keys: detached
//! tasks, one per key at a time, at most `LoadLimits::background` at once.
//! Callers never wait for them; when no slot is free the read is skipped and
//! a later request tries again.
use super::cache::{FAILURE_BACKOFF, Key, RETRY_INTERVAL};
use super::counter::{ReadSource, count_read_failure};
use super::engine::{LOAD_DEADLINE, Shared, read_primary};
use super::source::{BudgetSource, LoadError, RecordLoader, UtcClock};
use crate::http::Credential;
use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use tokio::sync::Semaphore;
use tokio::time::Instant;

#[derive(Debug)]
pub(super) struct Background {
    running: Mutex<HashSet<Key>>,
    slots: Arc<Semaphore>,
    limit: usize,
}

impl Background {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            running: Mutex::new(HashSet::new()),
            slots: Arc::new(Semaphore::new(limit)),
            limit,
        }
    }

    /// Whether any background read can ever run.
    pub(super) fn has_slots(&self) -> bool {
        self.limit > 0
    }

    /// Starts one read of the key in the background. `false` when none was
    /// started: one is already running for the key, or no slot is free.
    pub(super) fn spawn<L: RecordLoader, B: BudgetSource, C: UtcClock>(
        shared: &Arc<Shared<L, B, C>>,
        credential: &Credential,
        key: Key,
    ) -> bool {
        let Some(claim) = Claim::take(shared, key) else {
            return false;
        };
        let Ok(slot) = shared.background.slots.clone().try_acquire_owned() else {
            return false;
        };
        let credential = credential.duplicate();
        tokio::spawn(async move {
            let _slot = slot;
            let shared = &claim.shared;
            let deadline = Instant::now() + LOAD_DEADLINE;
            if let Err(error @ (LoadError::Unavailable | LoadError::PlanUnavailable)) =
                read_primary(shared, &credential, claim.key, deadline).await
            {
                count_read_failure(ReadSource::RecordBackground);
                // The pause starts again; the next retry is an interval away.
                let now = Instant::now();
                shared.records.failed(
                    claim.key,
                    now + FAILURE_BACKOFF,
                    now + RETRY_INTERVAL,
                    error == LoadError::PlanUnavailable,
                );
            }
        });
        true
    }

    fn running(&self) -> MutexGuard<'_, HashSet<Key>> {
        // Every write is a single insert or remove: a poisoned set is intact.
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The key's single-flight token; released on drop, also when the task panics.
struct Claim<L, B, C> {
    shared: Arc<Shared<L, B, C>>,
    key: Key,
}

impl<L, B, C> Claim<L, B, C> {
    fn take(shared: &Arc<Shared<L, B, C>>, key: Key) -> Option<Self> {
        shared.background.running().insert(key).then(|| Self {
            shared: shared.clone(),
            key,
        })
    }
}

impl<L, B, C> Drop for Claim<L, B, C> {
    fn drop(&mut self) {
        self.shared.background.running().remove(&self.key);
    }
}

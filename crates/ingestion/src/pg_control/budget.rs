//! Journal budget snapshot shared by every request of one adapter.
//!
//! Re-read lazily from the request path at most once per
//! [`SNAPSHOT_REREAD`], by one detached task (single flight): a cancelled
//! request does not abort the read, and the lock is never held across
//! `.await`. A failed read keeps the last good snapshot, which goes on ageing
//! and turns stale at 30 s (ADR-0001 §9). While no fresh snapshot is held
//! (before the first good read, or after a quiet spell longer than 30 s) a
//! request waits for the running read within its own deadline; otherwise it
//! answers at once from the last snapshot. It also answers at once while the
//! reads keep failing: a journal that hangs would otherwise hold every
//! request for its whole deadline only to refuse it.
//!
//! A request starts a due read before it loads its record ([`BudgetCell::kick`]),
//! so after a quiet spell both reads share the request deadline instead of
//! running one after the other.
use super::counter::{ReadSource, count_read_failure};
use super::source::{BudgetRead, BudgetSource};
use crate::budget_sampler::SNAPSHOT_REREAD;
use crate::journal_pg::{BudgetSnapshot, Observation, freshness};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::Instant;

/// A read that hangs must not block every later re-read.
pub(crate) const BUDGET_READ_DEADLINE: Duration = SNAPSHOT_REREAD;
/// A failed read this recent means the reads are failing: nobody waits for
/// the next one. Long enough to span a hung read and the gap before it.
const FAILING_WINDOW: Duration = Duration::from_secs(4);

/// An owned [`Observation`], so no lock outlives the observation.
#[derive(Clone, Debug)]
pub(super) enum Observed {
    Missing,
    Stale,
    Fresh {
        snapshot: Arc<BudgetSnapshot>,
        age_ms: u64,
    },
}

impl Observed {
    pub(super) fn as_observation(&self) -> Observation<'_> {
        match self {
            Self::Missing => Observation::Missing,
            Self::Stale => Observation::Stale,
            Self::Fresh { snapshot, age_ms } => Observation::Fresh {
                snapshot,
                age_ms: *age_ms,
            },
        }
    }
}

#[derive(Clone, Debug)]
enum Reading {
    /// No successful read yet.
    Unread,
    /// The last successful read found no global row.
    Missing,
    Read {
        snapshot: Arc<BudgetSnapshot>,
        read_at: Instant,
        admission: crate::admission::AdmissionSnapshot,
    },
}

#[derive(Debug)]
struct State {
    last: Reading,
    key_hysteresis: Arc<std::collections::HashSet<uuid::Uuid>>,
    listeners: Vec<std::sync::Weak<crate::admission::RateLimits>>,
    publication: u64,
    started_at: Option<Instant>,
    /// When the last read that ended had failed; `None` after a good one.
    failed_at: Option<Instant>,
    in_flight: Option<watch::Receiver<bool>>,
}

impl State {
    fn failing(&self, now: Instant) -> bool {
        self.failed_at
            .is_some_and(|failed| now.saturating_duration_since(failed) < FAILING_WINDOW)
    }
}

#[derive(Debug)]
pub(super) struct BudgetCell<B> {
    source: Arc<B>,
    state: Arc<Mutex<State>>,
}

/// A synchronous view of the reader's current snapshot at quota admission.
#[derive(Clone, Debug)]
pub(super) struct BudgetReader {
    state: Arc<Mutex<State>>,
}

impl BudgetReader {
    pub(super) fn snapshot(&self) -> Option<crate::admission::AdmissionSnapshot> {
        let state = lock(&self.state);
        if matches!(observe(&state.last, Instant::now()), Observed::Fresh { .. })
            && let Reading::Read { admission, .. } = &state.last
        {
            return Some(admission.clone());
        }
        None
    }

    pub(super) fn with_snapshot<T>(
        &self,
        evaluate: impl FnOnce(&BudgetSnapshot) -> T,
    ) -> Option<T> {
        // Keep publication locked through the local-delta check: no other
        // request can obtain a newer cut and prune past this snapshot.
        let state = lock(&self.state);
        match observe(&state.last, Instant::now()) {
            Observed::Fresh { snapshot, .. } => Some(evaluate(&snapshot)),
            Observed::Missing | Observed::Stale => None,
        }
    }
}

impl<B: BudgetSource> BudgetCell<B> {
    pub(super) fn reader(&self) -> BudgetReader {
        BudgetReader {
            state: self.state.clone(),
        }
    }

    pub(super) fn new(source: B) -> Self {
        Self {
            source: Arc::new(source),
            state: Arc::new(Mutex::new(State {
                last: Reading::Unread,
                key_hysteresis: Arc::default(),
                listeners: Vec::new(),
                publication: 0,
                started_at: None,
                failed_at: None,
                in_flight: None,
            })),
        }
    }

    pub(super) fn current(&self) -> (Observed, crate::admission::Snapshot) {
        let state = lock(&self.state);
        let observed = observe(&state.last, Instant::now());
        let rates = match (&observed, &state.last) {
            (Observed::Fresh { .. }, Reading::Read { admission, .. }) => {
                Ok(Some(admission.clone()))
            }
            (Observed::Missing, _) => Err(crate::journal::UnavailableReason::BudgetSnapshotMissing),
            _ => Err(crate::journal::UnavailableReason::BudgetSnapshotStale),
        };
        (observed, rates)
    }

    pub(super) fn subscribe(&self, rates: std::sync::Weak<crate::admission::RateLimits>) {
        let mut state = lock(&self.state);
        if matches!(observe(&state.last, Instant::now()), Observed::Fresh { .. })
            && let Reading::Read { admission, .. } = &state.last
            && let Some(rates) = rates.upgrade()
        {
            rates.observe_snapshot(admission);
        } else if let Some(rates) = rates.upgrade() {
            rates.invalidate_snapshot(state.publication);
        }
        state
            .listeners
            .retain(|listener| listener.strong_count() > 0);
        if !state
            .listeners
            .iter()
            .any(|listener| std::sync::Weak::ptr_eq(listener, &rates))
        {
            state.listeners.push(rates);
        }
    }

    /// Starts a due re-read without waiting for it.
    pub(super) fn kick(&self) {
        let _ = self.start_due_read();
    }

    /// The snapshot as of now; starts a re-read when one is due.
    pub(super) async fn observe(&self, deadline: Instant) -> Observed {
        if let Some(mut done) = self.start_due_read() {
            // Past the deadline the request answers from what is held; the
            // read itself goes on, so the next request benefits from it.
            let _ = tokio::time::timeout_at(deadline, done.wait_for(|done| *done)).await;
        }
        observe(&lock(&self.state).last, Instant::now())
    }

    /// Starts a read when none runs and the last started ≥ 2 s ago. Returns
    /// a receiver to wait on while the held snapshot is not fresh, unless
    /// the reads are failing.
    fn start_due_read(&self) -> Option<watch::Receiver<bool>> {
        let (started, waiter) = {
            let mut state = lock(&self.state);
            let now = Instant::now();
            let due = state
                .started_at
                .is_none_or(|started| now.saturating_duration_since(started) >= SNAPSHOT_REREAD);
            let started = (state.in_flight.is_none() && due).then(|| {
                let (sender, receiver) = watch::channel(false);
                state.started_at = Some(now);
                state.in_flight = Some(receiver);
                sender
            });
            let waiter = match observe(&state.last, now) {
                Observed::Fresh { .. } => None,
                Observed::Missing | Observed::Stale if state.failing(now) => None,
                Observed::Missing | Observed::Stale => state.in_flight.clone(),
            };
            (started, waiter)
        };
        // Spawned outside the lock: on a runtime that is shutting down the
        // future is dropped inside `spawn`, and its guard takes this lock.
        if let Some(sender) = started {
            let guard = InFlight {
                state: self.state.clone(),
                done: Some(sender),
            };
            tokio::spawn(read(self.source.clone(), guard));
        }
        waiter
    }
}

async fn read<B: BudgetSource>(source: Arc<B>, guard: InFlight) {
    let result = tokio::time::timeout(BUDGET_READ_DEADLINE, source.read())
        .await
        .unwrap_or(BudgetRead::Failed);
    let read_at = Instant::now();
    let mut state = lock(&guard.state);
    state.failed_at = matches!(result, BudgetRead::Failed).then_some(read_at);
    match result {
        BudgetRead::Snapshot(snapshot) => {
            let previous = state.key_hysteresis.clone();
            let snapshot = Arc::new(*snapshot);
            let admission =
                crate::admission::AdmissionSnapshot::update(snapshot.clone(), &previous, read_at);
            let is_fresh = freshness(
                snapshot.server_age_ms,
                Instant::now().saturating_duration_since(read_at),
            )
            .is_some();
            if is_fresh {
                state.key_hysteresis = admission.limited_organizations.clone();
                crate::admission::observe_key_shares(&admission);
            }
            publish(
                &mut state,
                is_fresh.then_some(&admission),
                admission.revision,
            );
            state.last = Reading::Read {
                snapshot,
                read_at,
                admission,
            };
        }
        BudgetRead::NoGlobalRow => {
            publish(&mut state, None, crate::admission::next_revision());
            state.last = Reading::Missing;
        }
        BudgetRead::Failed => count_read_failure(ReadSource::Budget),
    }
}

/// Budget -> Rate is the only lock order. RateLimits never calls BudgetCell
/// or ControlPlane. Notify before exposing Reading so old owned reader cuts
/// cannot advance an old policy after this atomic publication handoff.
fn publish(
    state: &mut State,
    admission: Option<&crate::admission::AdmissionSnapshot>,
    revision: u64,
) {
    state.publication = revision;
    state
        .listeners
        .retain(|listener| listener.strong_count() > 0);
    for rates in state.listeners.iter().filter_map(std::sync::Weak::upgrade) {
        if let Some(admission) = admission {
            rates.observe_snapshot(admission);
        } else {
            rates.invalidate_snapshot(revision);
        }
    }
}

/// The running read. Dropped at its end, or when the read task panics or is
/// aborted: either way the next read may start and waiters are woken, so no
/// failure can leave the snapshot unread for good.
struct InFlight {
    state: Arc<Mutex<State>>,
    done: Option<watch::Sender<bool>>,
}

impl Drop for InFlight {
    fn drop(&mut self) {
        let ended = {
            let mut state = lock(&self.state);
            state.in_flight = None;
            std::mem::take(&mut self.done)
        };
        // Nobody may be waiting; a closed channel is not an error here.
        if let Some(done) = ended {
            let _ = done.send(true);
        }
    }
}

fn observe(last: &Reading, now: Instant) -> Observed {
    match last {
        Reading::Unread | Reading::Missing => Observed::Missing,
        Reading::Read {
            snapshot, read_at, ..
        } => {
            match freshness(
                snapshot.server_age_ms,
                now.saturating_duration_since(*read_at),
            ) {
                Some(age_ms) => Observed::Fresh {
                    snapshot: snapshot.clone(),
                    age_ms,
                },
                None => Observed::Stale,
            }
        }
    }
}

/// A panic while the lock was held leaves a consistent state: every write
/// replaces whole fields.
fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

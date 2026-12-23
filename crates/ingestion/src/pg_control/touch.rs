//! Best-effort `backend_key_touch` (ADR-0003 п. 10, data-model `backend_key`):
//! uses are kept in memory per key row and sent at most once per five minutes
//! per key, never on the ACK path. A failed or skipped send loses nothing but
//! a diagnostic stamp; the browser signal waits for the next send instead.
//! Every stamp that does not go out is counted in
//! `ingest_key_touch_skipped_total{reason}` (`failed`, `busy`, `untracked`).
//!
//! No I/O here: the core decides when, a [`TouchSender`] sends. The sender
//! owns its own connection (see `PgTouch`): an abandoned send may hold it
//! until the server answers, and only later stamps may wait for that.
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;
use uuid::Uuid;

/// One send per key per this long (the column has hour precision).
pub(crate) const TOUCH_INTERVAL: Duration = Duration::from_secs(300);
/// A send that takes longer is abandoned and counts as failed. Generous: the
/// send is a detached task off the ACK path, and it may have to open the
/// sender's connection first (TCP and SCRAM), which the sender bounds at 2 s.
pub(crate) const TOUCH_TIMEOUT: Duration = Duration::from_secs(5);
/// Keys remembered at once; a key beyond them is not stamped until room frees.
pub(crate) const TRACKED_KEYS: usize = 10_000;
/// A key unused this long is forgotten when room is needed: its next use
/// is due anyway, so forgetting it changes nothing it would send.
pub(crate) const IDLE_EVICTION: Duration = Duration::from_secs(3600);
/// A full table is swept at most this often: the sweep walks every entry
/// under the lock on the request path. In between, a new key is untracked.
pub(crate) const SWEEP_INTERVAL: Duration = Duration::from_secs(60);
pub(crate) const SKIPPED_TOTAL: &str = "ingest_key_touch_skipped_total";

/// Why a stamp did not go out; the closed `reason` label.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Skip {
    /// The send failed or ran past [`TOUCH_TIMEOUT`].
    Failed,
    /// Another key's send held the slot; a plain stamp is not queued.
    Busy,
    /// The table was full: the key is not followed at all.
    Untracked,
}

impl Skip {
    #[cfg(test)]
    pub(crate) const ALL: [Self; 3] = [Self::Failed, Self::Busy, Self::Untracked];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Failed => "failed",
            Self::Busy => "busy",
            Self::Untracked => "untracked",
        }
    }
}

fn skipped(reason: Skip) {
    metrics::counter!(SKIPPED_TOTAL, "reason" => reason.label()).increment(1);
}

/// The send did not reach primary; nothing to report beyond that.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TouchFailed;

/// Sends one stamp for one key row.
pub(crate) trait TouchSender: Send + Sync + 'static {
    fn send(
        &self,
        key_id: Uuid,
        from_browser: bool,
    ) -> impl Future<Output = Result<(), TouchFailed>> + Send;
}

#[derive(Debug)]
struct KeyState {
    last_attempt: Option<Instant>,
    last_used: Instant,
    /// A browser use not yet delivered; OR-ed until a send carrying it succeeds.
    browser_pending: bool,
    /// A task (a send or a deferred flush) owns this key and will look at
    /// `browser_pending` when it is done, so there is never a second one.
    owned: bool,
}

impl KeyState {
    fn due(&self, now: Instant) -> bool {
        self.last_attempt
            .is_none_or(|at| now >= at + TOUCH_INTERVAL)
    }

    /// The key is handed to a send that starts now.
    fn claim(&mut self, now: Instant) -> bool {
        self.owned = true;
        self.last_attempt = Some(now);
        std::mem::take(&mut self.browser_pending)
    }
}

/// What a use asks the task side to do.
enum Start {
    Send(OwnedSemaphorePermit, bool),
    Wait(Instant),
}

pub(crate) struct KeyTouches<S> {
    shared: Arc<Shared<S>>,
}

struct Shared<S> {
    sender: S,
    keys: Mutex<Table>,
    /// One send at a time per adapter.
    slot: Arc<Semaphore>,
}

#[derive(Debug, Default)]
struct Table {
    keys: HashMap<Uuid, KeyState>,
    swept_at: Option<Instant>,
}

impl Table {
    /// Room for one more key. A full table is swept of idle keys at most
    /// once per [`SWEEP_INTERVAL`]; a key owned by a task stays, or that
    /// task would lose its state.
    fn make_room(&mut self, now: Instant) -> bool {
        let due = self
            .swept_at
            .is_none_or(|at| now.saturating_duration_since(at) >= SWEEP_INTERVAL);
        if self.keys.len() >= TRACKED_KEYS && due {
            self.swept_at = Some(now);
            self.keys.retain(|_, state| {
                state.owned || now.saturating_duration_since(state.last_used) < IDLE_EVICTION
            });
        }
        self.keys.len() < TRACKED_KEYS
    }
}

impl<S> std::fmt::Debug for KeyTouches<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("KeyTouches")
    }
}

impl<S: TouchSender> KeyTouches<S> {
    pub(crate) fn new(sender: S) -> Self {
        Self {
            shared: Arc::new(Shared {
                sender,
                keys: Mutex::new(Table::default()),
                slot: Arc::new(Semaphore::new(1)),
            }),
        }
    }

    /// An authorized request used `key_id`. Never waits.
    pub(crate) fn used(&self, key_id: Uuid, from_browser: bool) {
        let start = self.shared.note(key_id, from_browser, Instant::now());
        if let Some(start) = start {
            let owner = Owner {
                shared: self.shared.clone(),
                key_id,
                browser: false,
                settled: false,
            };
            tokio::spawn(drive(owner, start));
        }
    }
}

impl<S: TouchSender> Shared<S> {
    fn table(&self) -> MutexGuard<'_, Table> {
        self.keys.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn note(&self, key_id: Uuid, from_browser: bool, now: Instant) -> Option<Start> {
        let mut table = self.table();
        if !table.keys.contains_key(&key_id) && !table.make_room(now) {
            skipped(Skip::Untracked);
            return None;
        }
        let state = table.keys.entry(key_id).or_insert(KeyState {
            last_attempt: None,
            last_used: now,
            browser_pending: false,
            owned: false,
        });
        state.last_used = now;
        state.browser_pending |= from_browser;
        if state.owned {
            return None;
        }
        if !state.due(now) {
            let at = state.last_attempt.map(|at| at + TOUCH_INTERVAL)?;
            return state.browser_pending.then(|| {
                state.owned = true;
                Start::Wait(at)
            });
        }
        match self.slot.clone().try_acquire_owned() {
            Ok(permit) => Some(Start::Send(permit, state.claim(now))),
            // Another key is being sent: only a browser signal is worth a
            // wait for the slot; a plain stamp is retried on the next use.
            Err(_) if state.browser_pending => {
                state.owned = true;
                Some(Start::Wait(now))
            }
            Err(_) => {
                skipped(Skip::Busy);
                None
            }
        }
    }

    /// After the wait of a deferred flush: send what is still pending.
    fn claim_flush(&self, key_id: Uuid, permit: OwnedSemaphorePermit) -> Option<Start> {
        let mut table = self.table();
        let state = table.keys.get_mut(&key_id)?;
        if !state.browser_pending {
            state.owned = false;
            return None;
        }
        Some(Start::Send(permit, state.claim(Instant::now())))
    }

    /// Settles a send; a browser signal still pending keeps the key owned
    /// and names when the next send may go.
    fn finish(&self, key_id: Uuid, browser: bool, delivered: bool) -> Option<Instant> {
        if !delivered {
            skipped(Skip::Failed);
        }
        let mut table = self.table();
        let state = table.keys.get_mut(&key_id)?;
        state.browser_pending |= browser && !delivered;
        let next = state
            .last_attempt
            .filter(|_| state.browser_pending)
            .map(|at| at + TOUCH_INTERVAL);
        state.owned = next.is_some();
        next
    }

    /// The key's task ended without settling it (a panic, or the slot
    /// closed): the next use may start a new one, the browser signal waits.
    fn release(&self, key_id: Uuid, browser: bool) {
        if let Some(state) = self.table().keys.get_mut(&key_id) {
            state.owned = false;
            state.browser_pending |= browser;
        }
    }
}

/// The key's task. Releases the key unless the task settled it, so a panic in
/// a send cannot leave the key owned for good (never stamped, never evicted).
struct Owner<S: TouchSender> {
    shared: Arc<Shared<S>>,
    key_id: Uuid,
    /// The browser signal of the send under way.
    browser: bool,
    settled: bool,
}

impl<S: TouchSender> Drop for Owner<S> {
    fn drop(&mut self) {
        if !self.settled {
            self.shared.release(self.key_id, self.browser);
        }
    }
}

/// The one task of a key: sends, and while a browser signal stays pending,
/// waits for the next allowed instant and sends again.
async fn drive<S: TouchSender>(mut owner: Owner<S>, start: Start) {
    let (shared, key_id) = (owner.shared.clone(), owner.key_id);
    let mut step = start;
    loop {
        let (permit, browser) = match step {
            Start::Send(permit, browser) => (permit, browser),
            Start::Wait(at) => {
                tokio::time::sleep_until(at).await;
                let Ok(permit) = shared.slot.clone().acquire_owned().await else {
                    return;
                };
                let Some(Start::Send(permit, browser)) = shared.claim_flush(key_id, permit) else {
                    owner.settled = true;
                    return;
                };
                (permit, browser)
            }
        };
        owner.browser = browser;
        let sent = tokio::time::timeout(TOUCH_TIMEOUT, shared.sender.send(key_id, browser)).await;
        drop(permit);
        owner.browser = false;
        match shared.finish(key_id, browser, matches!(sent, Ok(Ok(())))) {
            Some(at) => step = Start::Wait(at),
            None => {
                owner.settled = true;
                return;
            }
        }
    }
}

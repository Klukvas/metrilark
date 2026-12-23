//! Test-only transaction model. Not evidence of PostgreSQL/replica correctness.
use super::{
    BusinessKey, DurabilityMode, EventKey, JournalWriter, KeyMatches, Persistence,
    UnavailableReason, WriteError, WriteInput, WriteOutput, WritePlan,
};
use chrono::{DateTime, Utc};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::{
    sync::{Mutex as AsyncMutex, Notify, Semaphore},
    time::Instant,
};

#[derive(Clone, Debug)]
pub struct FakeClocks {
    state: Arc<Mutex<(DateTime<Utc>, Instant)>>,
}
impl FakeClocks {
    pub fn new(utc: DateTime<Utc>, monotonic: Instant) -> Self {
        Self {
            state: Arc::new(Mutex::new((utc, monotonic))),
        }
    }
    pub fn set_utc(&self, utc: DateTime<Utc>) {
        self.state.lock().expect("clock lock").0 = utc;
    }
    pub fn advance_monotonic(&self, duration: Duration) {
        let mut state = self.state.lock().expect("clock lock");
        state.1 += duration;
    }
    pub fn utc(&self) -> DateTime<Utc> {
        self.state.lock().expect("clock lock").0
    }
    pub fn monotonic(&self) -> Instant {
        self.state.lock().expect("clock lock").1
    }
}
/// One-shot deterministic rendezvous; no sleeps and no missed notifications.
#[derive(Debug)]
pub struct Gate {
    entered: Notify,
    release: Semaphore,
}
impl Default for Gate {
    fn default() -> Self {
        Self {
            entered: Notify::new(),
            release: Semaphore::new(0),
        }
    }
}
impl Gate {
    pub async fn entered(&self) {
        self.entered.notified().await;
    }
    pub fn release(&self) {
        self.release.add_permits(1);
    }
    async fn wait(&self) {
        self.entered.notify_one();
        self.release.acquire().await.expect("gate open").forget();
    }
}
#[derive(Clone, Debug, Default)]
pub struct Fault {
    pub begin_timeout: bool,
    pub lock_timeout: bool,
    pub ack_timeout: bool,
    /// EOF/timeout, with either possible persistence outcome.
    pub unknown_commit: Option<bool>,
    /// Staged COMMIT can be released explicitly after the 503.
    pub late_commit: bool,
    pub replica_barrier: bool,
    pub before_locks: Option<Arc<Gate>>,
    pub before_commit: Option<Arc<Gate>>,
    pub before_ack: Option<Arc<Gate>>,
}
#[derive(Clone, Debug, Default)]
pub struct FakeSnapshot {
    pub keys: KeyMatches,
    pub records: Vec<crate::record::JournalRecord>,
    pub discarded_connections: usize,
    pub acknowledgements: usize,
    pub replica_barriers: usize,
}
type EventDomain = (uuid::Uuid, &'static str, String);
type BusinessDomain = (uuid::Uuid, String, [u8; 16]);
#[derive(Default)]
struct FakeState {
    snapshot: FakeSnapshot,
    events: BTreeMap<EventDomain, Vec<EventKey>>,
    businesses: BTreeMap<BusinessDomain, Vec<BusinessKey>>,
}
impl std::fmt::Debug for FakeState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FakeState([redacted])")
    }
}
#[derive(Debug)]
pub struct FakeJournal {
    pub clocks: FakeClocks,
    transaction: AsyncMutex<()>,
    state: Mutex<FakeState>,
    next_fault: Mutex<Fault>,
    pending: Mutex<Vec<WritePlan>>,
}
impl FakeJournal {
    pub fn new(clocks: FakeClocks) -> Self {
        Self {
            clocks,
            transaction: AsyncMutex::new(()),
            state: Mutex::new(FakeState::default()),
            next_fault: Mutex::new(Fault::default()),
            pending: Mutex::new(Vec::new()),
        }
    }
    pub fn fault_next(&self, fault: Fault) {
        *self.next_fault.lock().expect("fault lock") = fault;
    }
    pub fn snapshot(&self) -> FakeSnapshot {
        {
            let state = self.state.lock().expect("state lock");
            FakeSnapshot {
                keys: KeyMatches {
                    events: state.events.values().flatten().cloned().collect(),
                    businesses: state.businesses.values().flatten().cloned().collect(),
                },
                ..state.snapshot.clone()
            }
        }
    }
    /// Applies a late server-side COMMIT. No response path remains to ACK it.
    pub async fn finish_late_commits(&self) {
        let _lock = self.transaction.lock().await;
        let plans = std::mem::take(&mut *self.pending.lock().expect("pending lock"));
        for plan in plans {
            self.commit(&plan);
        }
    }
    pub fn seed_keys(&self, keys: KeyMatches) {
        let mut state = self.state.lock().expect("state lock");
        state.events = BTreeMap::new();
        state.businesses = BTreeMap::new();
        insert_keys(&mut state, &keys.events, &keys.businesses);
    }
    fn commit(&self, plan: &WritePlan) {
        let mut state = self.state.lock().expect("state lock");
        insert_keys(&mut state, &plan.event_keys, &plan.business_keys);
        state.snapshot.records.extend(plan.records.clone());
    }
    fn lookup(&self, input: &WriteInput, now: DateTime<Utc>) -> KeyMatches {
        let state = self.state.lock().expect("state lock");
        let events = input
            .candidates
            .iter()
            .filter_map(|candidate| {
                let id = candidate.event_id.as_ref()?;
                state.events.get(&(
                    input.tenant.environment_id,
                    input.tenant.source_class.as_str(),
                    id.clone(),
                ))
            })
            .flatten()
            .filter(|key| in_window(key.accepted_at, now, 96))
            .cloned()
            .collect();
        let businesses = input
            .candidates
            .iter()
            .filter_map(|candidate| candidate.prepared.as_ref().ok())
            .flat_map(|event| {
                event.business_tags.iter().filter_map(|tag| {
                    state.businesses.get(&(
                        input.tenant.environment_id,
                        event.name.clone(),
                        tag.tag,
                    ))
                })
            })
            .flatten()
            .filter(|key| in_window(key.accepted_at, now, 168))
            .cloned()
            .collect();
        KeyMatches { events, businesses }
    }
    fn discard(&self, reason: UnavailableReason, persistence: Persistence) -> WriteError {
        self.state
            .lock()
            .expect("state lock")
            .snapshot
            .discarded_connections += 1;
        WriteError::unavailable(reason, persistence)
    }
    fn expired_ack(&self, input: &WriteInput) -> bool {
        self.clocks
            .monotonic()
            .saturating_duration_since(input.body_completed)
            >= Duration::from_secs(25)
    }
    async fn run(&self, input: WriteInput, fault: Fault) -> Result<WriteOutput, WriteError> {
        if fault.begin_timeout
            || self
                .clocks
                .monotonic()
                .saturating_duration_since(input.body_completed)
                > Duration::from_secs(2)
        {
            return Err(self.discard(UnavailableReason::BeginDeadline, Persistence::NotWritten));
        }
        let received_at = self.clocks.utc(); // Primary timestamp BEFORE advisory wait.
        let lock_started = self.clocks.monotonic();
        if let Some(gate) = &fault.before_locks {
            gate.wait().await;
        }
        if fault.lock_timeout {
            return Err(self.discard(UnavailableReason::EventIdRace, Persistence::NotWritten));
        }
        let _lock = self.transaction.lock().await;
        if self
            .clocks
            .monotonic()
            .saturating_duration_since(lock_started)
            > Duration::from_secs(2)
        {
            return Err(self.discard(UnavailableReason::EventIdRace, Persistence::NotWritten));
        }
        // A late backend still owns locks; model retry as lock_timeout until it commits.
        if !self.pending.lock().expect("pending lock").is_empty() {
            return Err(self.discard(UnavailableReason::EventIdRace, Persistence::NotWritten));
        }
        let plan =
            crate::decision::resolve_batch(&input, received_at, &self.lookup(&input, received_at))?;
        if let Some(gate) = &fault.before_commit {
            gate.wait().await;
        }
        self.finish(input, plan, fault).await
    }
    async fn finish(
        &self,
        input: WriteInput,
        plan: WritePlan,
        fault: Fault,
    ) -> Result<WriteOutput, WriteError> {
        if fault.late_commit {
            self.pending.lock().expect("pending lock").push(plan);
            return Err(self.discard(UnavailableReason::AckDeadline, Persistence::Unknown));
        }
        if let Some(persisted) = fault.unknown_commit {
            if persisted {
                self.commit(&plan);
            }
            return Err(self.discard(UnavailableReason::CommitUnknown, Persistence::Unknown));
        }
        self.commit(&plan);
        if let Some(gate) = &fault.before_ack {
            gate.wait().await;
        }
        self.acknowledge(input, plan, fault.ack_timeout, fault.replica_barrier)
    }
    fn acknowledge(
        &self,
        input: WriteInput,
        plan: WritePlan,
        ack_timeout: bool,
        replica_barrier: bool,
    ) -> Result<WriteOutput, WriteError> {
        let persistence = if plan.records.is_empty() {
            Persistence::NotWritten
        } else {
            Persistence::CommittedWithoutAck
        };
        if ack_timeout || self.expired_ack(&input) {
            return Err(self.discard(UnavailableReason::AckDeadline, persistence));
        }
        if plan.records.is_empty()
            && input.context.budgets.durability == DurabilityMode::Synchronous
        {
            self.state
                .lock()
                .expect("state lock")
                .snapshot
                .replica_barriers += 1;
            if replica_barrier {
                return Err(self.discard(UnavailableReason::LsnBarrier, Persistence::NotWritten));
            }
        }
        metrics::counter!("ingest_cleaner_mismatch_total")
            .increment(plan.cleaner_mismatches as u64);
        self.state
            .lock()
            .expect("state lock")
            .snapshot
            .acknowledgements += 1;
        Ok(plan.output)
    }
}
impl JournalWriter for FakeJournal {
    async fn write(&self, input: WriteInput) -> Result<WriteOutput, WriteError> {
        let fault = std::mem::take(&mut *self.next_fault.lock().expect("fault lock"));
        let mut attempt = Attempt {
            journal: self,
            armed: true,
        };
        let result = self.run(input, fault).await;
        attempt.armed = false;
        result
    }
}

fn in_window(accepted: DateTime<Utc>, now: DateTime<Utc>, hours: i64) -> bool {
    accepted >= now - chrono::Duration::hours(hours) && accepted < now + chrono::Duration::hours(1)
}
fn insert_keys(state: &mut FakeState, events: &[EventKey], businesses: &[BusinessKey]) {
    for key in events {
        state
            .events
            .entry((
                key.environment_id,
                key.source_class.as_str(),
                key.event_id.clone(),
            ))
            .or_default()
            .push(key.clone());
    }
    for key in businesses {
        state
            .businesses
            .entry((key.environment_id, key.name.clone(), key.fingerprint.tag))
            .or_default()
            .push(key.clone());
    }
}
struct Attempt<'a> {
    journal: &'a FakeJournal,
    armed: bool,
}
impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.journal
                .state
                .lock()
                .expect("state lock")
                .snapshot
                .discarded_connections += 1;
        }
    }
}

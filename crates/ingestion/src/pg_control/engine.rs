//! Control-plane core without I/O of its own (ADR-0001 §13, ADR-0002 §10).
//!
//! `lookup`: a negative entry younger than 60 s → unknown; a fresh positive
//! one → served (from 45 s of age a background refresh starts); otherwise a
//! synchronous load under the adapter deadline. The deadline covers the whole
//! load: the wait for a load slot (in arrival order, while 100 ms are still
//! left for the read) and the read. A request that waited for its slot looks
//! at the caches again first, so a burst on one key costs at most as many
//! reads as there are slots.
//!
//! A load that got no slot in time, or whose read failed or did not end
//! inside the deadline, is a failed load: it is counted, the key is paused
//! and the request is answered from what is held now. In the pause (3 s; 1 s
//! in a core without background slots) no request reads the key; a
//! background retry starts as soon as a background slot is free, at most once
//! a second, and each failed one starts the pause again. When the pause has
//! run out, one request at a time reads the key again and the others are
//! still answered at once, so a control plane that is down holds one request
//! of a key, not all of them.
//!
//! What is held: a public record is served stale (≤ 360 s from its send,
//! never past its hard deadline). When nothing may be served and the key was
//! known within the last hour (a light mark, not the record: moka may have
//! dropped the record itself), the answer is `Expired`, which the HTTP layer
//! refuses with `backend_key_ttl_expired` or `stale_if_error_public_id`; a
//! key never loaded is `Unavailable`. Only a fresh record or a stale public
//! one ever leaves the adapter.
//! `refresh` reads primary past both caches, waits for its slot the same way,
//! never serves stale and pauses nothing.
//!
//! A public identifier and a backend key come with the failed-search gate
//! (ADR-0004 п. 5, 2-37, SEC-01). A request load reserves it before it waits for a load slot, so a
//! refused request frees its HTTP slot at once; a cache hit never reaches it.
//! One load of a key holds the reservation and reads; the other requests of
//! that key neither reserve nor read, they wait for its outcome and answer
//! from the cache it filled, and when it filled nothing (a failure pauses the
//! key, a cancellation does not) the next one takes its place, reservation
//! included. Only a read that answered "unknown" spends it, or a request
//! cancelled after its read was sent; one cancelled while it waits for a slot
//! spends nothing. A refused load is served like a failed one but pauses
//! nothing: a stale public record if one may be served, the refusal otherwise.
//! Every served record gets the verdict of the current budget snapshot laid
//! over a clone; the cache never holds one.
use super::background::Background;
use super::budget::{BudgetCell, Observed};
use super::cache::{FAILURE_BACKOFF, Key, Pause, RETRY_INTERVAL, RecordCache, cache_key};
use super::counter::{Outcome, ReadSource, count, count_read_failure};
use super::last_load::LastLoad;
use super::lifetime::{Age, as_stale, classify, may_serve_stale};
use super::source::{BudgetSource, LoadError, LoadProgress, RecordLoader, UtcClock};
use super::unpublished::refused_unpublished;
use super::verdict::overlay;
use crate::admission::{
    FailedLookupPermit, FailedLookupRefusal, LookupKind, PublicIdGate, count_refusal,
};
use crate::http::{ControlPlane, Credential, Lookup, Resolved};
use chrono::{DateTime, Utc};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Semaphore, SemaphorePermit};
use tokio::time::Instant;

/// Whole record load, below the 500 ms the HTTP layer allows the lookup: past
/// that outer timeout the future is dropped before any stale branch could run.
pub(crate) const LOAD_DEADLINE: Duration = Duration::from_millis(400);
/// A read is sent only with this much of the deadline left. A load is five
/// statements in a row and more, so one sent later could not end in time,
/// and a statement cut by the deadline keeps its pool connection until the
/// server is done with it.
pub(crate) const MIN_READ: Duration = Duration::from_millis(100);
/// A fresh hit this old starts a background refresh.
pub(crate) const BACKGROUND_REFRESH_AGE: Duration = Duration::from_secs(45);

/// Concurrent loads. A request load past the limit waits for a slot inside
/// its own deadline; a background one is skipped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LoadLimits {
    pub(crate) sync: usize,
    pub(crate) background: usize,
}

impl LoadLimits {
    /// Shares of the control-plane pool, not the fixed 16 and 8 of the
    /// council: those exceed the default pool of 10, and a load that waits
    /// for a connection spends its 400 ms deadline there and then pauses the
    /// key. 60 % for requests, at least one; for background refreshes one
    /// from a pool of 3 (from 3 on one connection is still left over), 20 %
    /// from 10, none at 1 or 2: a hot key is then read again synchronously
    /// at 60 s, and a failed load pauses its key for a second only. The rest
    /// is for readiness; the key stamp has a connection of its own
    /// (`PgTouch`).
    pub(crate) fn of_pool(max_connections: u32) -> Self {
        let size = usize::try_from(max_connections).unwrap_or(usize::MAX);
        Self {
            sync: (size.saturating_mul(3) / 5).max(1),
            background: match size {
                0..=2 => 0,
                3..=9 => 1,
                _ => size / 5,
            },
        }
    }
}

/// What the caches answer without a read.
enum Cached<'a> {
    Answer(Found, Outcome),
    /// Nothing fresh is held and the key may be read; with the probe when
    /// this request is the one that reads it again after its pause.
    Miss(Option<Probe<'a>>),
}

/// What is held for a key right now.
enum Held {
    Unknown,
    Fresh(Resolved, Duration),
    /// Nothing fresh; the record, if any, is inside its stale window.
    Old(Option<Resolved>),
}

/// The one request that reads a key again after its pause has run out.
/// Released on drop, also when the request is cancelled, so the next one
/// can take its place.
struct Probe<'a> {
    records: &'a RecordCache,
    key: Key,
}

impl<'a> Probe<'a> {
    fn begin(records: &'a RecordCache, key: Key) -> Option<Self> {
        // Built only when the claim was taken: a probe that is dropped
        // releases the claim, and must not release another request's.
        records.begin_probe(key).then(|| Self { records, key })
    }
}

impl Drop for Probe<'_> {
    fn drop(&mut self) {
        self.records.end_probe(&self.key);
    }
}

/// How a gated request load ends its wait for the key.
// The answer carries a record inline, as `Found` does on every cache hit.
#[allow(clippy::large_enum_variant)]
enum Lead<'a> {
    /// This load holds the reservation and reads.
    Holder(FailedLookupPermit, Gated<'a>),
    /// Answered without a read: from the cache, a refusal or a timeout.
    Answered((Found, Outcome)),
}

/// The one load of a key that holds the failed-search reservation; released
/// on drop, also when the request is cancelled.
struct Gated<'a> {
    records: &'a RecordCache,
    key: Key,
}

impl<'a> Gated<'a> {
    fn begin(records: &'a RecordCache, key: Key) -> Option<Self> {
        records.begin_gated(key).then(|| Self { records, key })
    }
}

impl Drop for Gated<'_> {
    fn drop(&mut self) {
        self.records.end_gated(&self.key);
    }
}

// A record is the normal cache hit; boxing it adds an allocation per lookup.
#[allow(clippy::large_enum_variant)]
pub(super) enum Found {
    Record(Resolved),
    Unknown,
    /// Known lately, nothing servable now.
    Expired,
    Unavailable,
    PlanUnavailable {
        stale: bool,
    },
    /// Refused by the failed-search gate before the read was sent.
    Limited(FailedLookupRefusal),
}

pub(crate) struct ControlCore<L, B, C> {
    shared: Arc<Shared<L, B, C>>,
    local_delta: crate::journal_pg::LocalDelta,
    unpublished: Option<Arc<crate::budget_sampler::UnpublishedOrganizations>>,
}

pub(super) struct Shared<L, B, C> {
    pub(super) loader: L,
    pub(super) clock: C,
    pub(super) records: RecordCache,
    pub(super) background: Background,
    /// Newest successful load by any path; ingest's readiness reads it.
    last_load: Arc<LastLoad>,
    budget: BudgetCell<B>,
    sync_loads: Semaphore,
    #[cfg(test)]
    limits: LoadLimits,
}

impl<L, B, C> std::fmt::Debug for ControlCore<L, B, C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ControlCore([redacted])")
    }
}

impl<L: RecordLoader, B: BudgetSource, C: UtcClock> ControlCore<L, B, C> {
    #[cfg(feature = "test-hooks")]
    pub(super) async fn load_record_for_test(
        &self,
        credential: &Credential,
    ) -> Result<(Resolved, Duration), LoadError> {
        let sent_utc = self.shared.clock.now();
        let progress = LoadProgress::default();
        let started = Instant::now();
        let record = self
            .shared
            .loader
            .load(credential, started, sent_utc, &progress)
            .await?;
        Ok((record, started.elapsed()))
    }

    pub(crate) fn new(loader: L, budget: B, clock: C, limits: LoadLimits) -> Self {
        Self {
            local_delta: crate::journal_pg::LocalDelta::unavailable(),
            unpublished: None,
            shared: Arc::new(Shared {
                loader,
                clock,
                records: RecordCache::new(),
                background: Background::new(limits.background),
                last_load: Arc::new(LastLoad::default()),
                budget: BudgetCell::new(budget),
                sync_loads: Semaphore::new(limits.sync),
                #[cfg(test)]
                limits,
            }),
        }
    }

    pub(crate) fn with_local_delta(mut self, delta: crate::journal_pg::LocalDelta) -> Self {
        self.local_delta = delta;
        self
    }

    pub(crate) fn with_unpublished(
        mut self,
        unpublished: Arc<crate::budget_sampler::UnpublishedOrganizations>,
    ) -> Self {
        self.unpublished = Some(unpublished);
        self
    }

    /// A new organization's refusal asks this instance's sampler to read the
    /// CP windows early instead of at its next minute read (ADR-0004 п. 6).
    fn note_unpublished(&self, resolved: &Resolved, observed: &Observed) {
        let (Some(unpublished), Observed::Fresh { snapshot, .. }) = (&self.unpublished, observed)
        else {
            return;
        };
        if let Some(organization) = refused_unpublished(
            resolved.budget_refusal,
            resolved.tenant.organization_id,
            &snapshot.quota,
        ) {
            unpublished.note(organization);
        }
    }

    /// The newest successful load, shared with readiness.
    pub(crate) fn last_load(&self) -> Arc<LastLoad> {
        Arc::clone(&self.shared.last_load)
    }

    #[cfg(test)]
    pub(crate) fn limits(&self) -> LoadLimits {
        self.shared.limits
    }

    /// Drops every cached record, as moka does on its own clock: what
    /// follows must not depend on the record still being there.
    #[cfg(test)]
    pub(crate) fn evict_records(&self) {
        self.shared.records.evict_records();
    }

    async fn find(
        &self,
        credential: &Credential,
        key: Key,
        deadline: Instant,
        gate: Option<&PublicIdGate>,
    ) -> (Found, Outcome) {
        match self.cached(credential, key, false) {
            Cached::Answer(found, outcome) => (found, outcome),
            Cached::Miss(probe) => self.load(credential, key, deadline, probe, gate).await,
        }
    }

    /// `probing`: the caller already is the request that reads the key again
    /// after its pause, and is not held back by it. Any other caller that
    /// finds the pause over becomes that request or is answered at once.
    fn cached(&self, credential: &Credential, key: Key, probing: bool) -> Cached<'_> {
        let shared = &self.shared;
        let now = Instant::now();
        let pause = shared.records.pause(&key, now);
        let stale = match self.held(key, now) {
            Held::Unknown => return Cached::Answer(Found::Unknown, Outcome::NegativeHit),
            Held::Fresh(record, age) => {
                if age >= BACKGROUND_REFRESH_AGE
                    || record
                        .plan
                        .quota
                        .as_ref()
                        .is_some_and(|quota| self.shared.clock.now() >= quota.end)
                {
                    self.refresh_in_background(credential, key, pause, now);
                }
                return Cached::Answer(Found::Record(record), Outcome::Hit);
            }
            Held::Old(stale) => stale,
        };
        let held = |stale| {
            let (found, outcome) = self.fallback(key, stale);
            Cached::Answer(found, outcome)
        };
        match pause {
            // In the pause after a failed load: that failure stands.
            Pause::Active => {
                self.retry_in_background(credential, key, now);
                held(stale)
            }
            // The pause has run out: one request reads the key again, and
            // until its load ends the others are answered as in the pause.
            Pause::Over if !probing => match Probe::begin(&shared.records, key) {
                Some(probe) => Cached::Miss(Some(probe)),
                None => held(stale),
            },
            Pause::Over | Pause::None => Cached::Miss(None),
        }
    }

    fn held(&self, key: Key, now: Instant) -> Held {
        let shared = &self.shared;
        if shared.records.is_known_unknown(&key, now) {
            return Held::Unknown;
        }
        let Some(record) = shared.records.positive(&key) else {
            return Held::Old(None);
        };
        match classify(&record, now, shared.clock.now()) {
            Age::Fresh(age) => Held::Fresh(record, age),
            // Usable after a failed load: a public one inside its stale window.
            Age::Stale => Held::Old(Some(record)),
            // Kept: it serves again once the UTC clock catches up.
            Age::Behind => Held::Old(None),
            Age::Expired => {
                shared.records.forget(&key, record.fetched_at);
                Held::Old(None)
            }
        }
    }

    /// The refresh of a hot record; one that failed is tried again as a
    /// paused key is.
    fn refresh_in_background(&self, credential: &Credential, key: Key, pause: Pause, now: Instant) {
        if pause == Pause::Active {
            self.retry_in_background(credential, key, now);
        } else {
            Background::spawn(&self.shared, credential, key);
        }
    }

    /// The retry of a paused key, at most one per [`RETRY_INTERVAL`]. A retry
    /// that found no free background slot is not counted as one: the next
    /// request tries again.
    fn retry_in_background(&self, credential: &Credential, key: Key, now: Instant) {
        let shared = &self.shared;
        if shared.records.retry_due(&key, now) && Background::spawn(shared, credential, key) {
            shared.records.retry_started(key, now);
        }
    }

    /// After a failed load: a public record inside its stale window is
    /// served stale; otherwise a key known lately is `Expired`.
    fn fallback(&self, key: Key, stale: Option<Resolved>) -> (Found, Outcome) {
        match stale.and_then(as_stale) {
            Some(record) => (Found::Record(record), Outcome::Stale),
            None if self.shared.records.plan_failure(&key) => self.plan_unserved(key),
            None => self.unserved(key),
        }
    }

    fn plan_unserved(&self, key: Key) -> (Found, Outcome) {
        if self
            .shared
            .records
            .auth_expired(&key, self.shared.clock.now())
        {
            return self.unserved(key);
        }
        let stale = self
            .shared
            .records
            .plan_expired(&key, self.shared.clock.now())
            == Some(true);
        (Found::PlanUnavailable { stale }, Outcome::Unavailable)
    }

    fn unserved(&self, key: Key) -> (Found, Outcome) {
        if self.shared.records.is_known(&key, Instant::now()) {
            (Found::Expired, Outcome::Expired)
        } else {
            (Found::Unavailable, Outcome::Unavailable)
        }
    }

    /// The answer after a failed load, from what is held now and not from
    /// what the request saw before it: an "unknown" that arrived meanwhile
    /// is not undone by a stale record. The key is paused: with background
    /// slots the first request inside the pause starts a retry; without them
    /// only a request can read the key again, so the pause is one retry
    /// interval.
    fn failed(&self, key: Key, plan_failure: bool) -> (Found, Outcome) {
        let now = Instant::now();
        match self.held(key, now) {
            Held::Unknown => (Found::Unknown, Outcome::NegativeHit),
            Held::Fresh(record, _) => (Found::Record(record), Outcome::Hit),
            Held::Old(stale) => {
                let pause = if self.shared.background.has_slots() {
                    FAILURE_BACKOFF
                } else {
                    RETRY_INTERVAL
                };
                self.shared
                    .records
                    .failed(key, now + pause, now, plan_failure);
                self.fallback(key, stale)
            }
        }
    }

    async fn load(
        &self,
        credential: &Credential,
        key: Key,
        deadline: Instant,
        probe: Option<Probe<'_>>,
        gate: Option<&PublicIdGate>,
    ) -> (Found, Outcome) {
        let shared = &self.shared;
        let mut probe = probe;
        // Before the wait for a slot: a waiting load holds an HTTP slot too.
        let (mut permit, _gated) = match gate {
            Some(gate) => match self.lead(credential, key, deadline, &mut probe, gate).await {
                Lead::Holder(permit, held) => (Some(permit), Some(held)),
                Lead::Answered(answer) => return answer,
            },
            None => (None, None),
        };
        let _slot = match shared.sync_loads.try_acquire() {
            Ok(slot) => slot,
            Err(_) => {
                let waited = slot(&shared.sync_loads, deadline).await;
                // Another request may have settled the key meanwhile.
                match (self.cached(credential, key, probe.is_some()), waited) {
                    // The unarmed permit releases on drop: no read was sent.
                    (Cached::Answer(found, outcome), _) => return (found, outcome),
                    (Cached::Miss(claimed), Some(slot)) => {
                        probe = probe.or(claimed);
                        slot
                    }
                    // No slot in time: no read was sent, and for this
                    // request the control plane did not answer.
                    (Cached::Miss(_), None) => {
                        count_read_failure(ReadSource::RecordQueue);
                        return self.failed(key, false);
                    }
                }
            }
        };
        // Held until the read has ended and settled the pause either way.
        let _probe = probe;
        // The read is sent: a request cancelled from here on spends.
        if let Some(permit) = permit.as_mut() {
            permit.arm();
        }
        let read = read_primary(shared, credential, key, deadline).await;
        // Only a primary "unknown" spends the budget.
        if let Some(permit) = permit {
            if matches!(read, Err(LoadError::Unknown)) {
                permit.failed();
            } else {
                permit.released();
            }
        }
        match read {
            Ok(record) => (Found::Record(record), Outcome::Loaded),
            Err(LoadError::Unknown) => (Found::Unknown, Outcome::Unknown),
            Err(error @ (LoadError::Unavailable | LoadError::PlanUnavailable)) => {
                count_read_failure(ReadSource::Record);
                self.failed(key, error == LoadError::PlanUnavailable)
            }
        }
    }

    /// Becomes the one load of `key` that holds the failed-search reservation,
    /// or answers without a read. While another load holds it this request
    /// waits for its outcome and answers from the cache it filled; it never
    /// reads alongside it, so concurrent requests cost one read and one unit.
    async fn lead<'a>(
        &'a self,
        credential: &Credential,
        key: Key,
        deadline: Instant,
        probe: &mut Option<Probe<'a>>,
        gate: &PublicIdGate,
    ) -> Lead<'a> {
        loop {
            if let Some(held) = Gated::begin(&self.shared.records, key) {
                return match gate.reserve() {
                    Ok(permit) => Lead::Holder(permit, held),
                    Err(refusal) => Lead::Answered(self.limited(key, gate.kind(), refusal)),
                };
            }
            if !self.holder_ended(key, deadline).await {
                // As a load that got no slot in time: nothing was read.
                count_read_failure(ReadSource::RecordQueue);
                return Lead::Answered(self.failed(key, false));
            }
            match self.cached(credential, key, probe.is_some()) {
                Cached::Answer(found, outcome) => return Lead::Answered((found, outcome)),
                Cached::Miss(claimed) => *probe = probe.take().or(claimed),
            }
        }
    }

    /// Waits until no load of `key` holds the reservation; false at the
    /// deadline.
    async fn holder_ended(&self, key: Key, deadline: Instant) -> bool {
        let records = &self.shared.records;
        loop {
            let notified = records.gated_done().notified();
            tokio::pin!(notified);
            // Registered before the check: an end in between is not missed.
            notified.as_mut().enable();
            if !records.is_gated(&key) {
                return true;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return false;
            }
        }
    }

    /// No read was sent: what is held now is served as after a failed load,
    /// without a pause, and otherwise the refusal. A stale public record keeps
    /// its project working while an enumeration has emptied the gate.
    fn limited(
        &self,
        key: Key,
        kind: LookupKind,
        refusal: FailedLookupRefusal,
    ) -> (Found, Outcome) {
        match self.held(key, Instant::now()) {
            Held::Unknown => (Found::Unknown, Outcome::NegativeHit),
            Held::Fresh(record, _) => (Found::Record(record), Outcome::Hit),
            Held::Old(stale) => match stale.and_then(as_stale) {
                // Still a refusal of the gate; the HTTP layer counts the rest.
                Some(record) => {
                    count_refusal(kind, refusal);
                    (Found::Record(record), Outcome::Stale)
                }
                None => (Found::Limited(refusal), Outcome::Limited),
            },
        }
    }

    /// A primary read past both caches. A failure changes no cache, pauses
    /// nothing and serves nothing.
    async fn reload(
        &self,
        credential: &Credential,
        key: Key,
        deadline: Instant,
    ) -> (Found, Outcome) {
        let shared = &self.shared;
        let Some(_slot) = slot(&shared.sync_loads, deadline).await else {
            count_read_failure(ReadSource::RecordQueue);
            return self.unserved(key);
        };
        match read_primary(shared, credential, key, deadline).await {
            Ok(record) => (Found::Record(record), Outcome::Loaded),
            Err(LoadError::Unknown) => (Found::Unknown, Outcome::Unknown),
            Err(LoadError::Unavailable) => {
                count_read_failure(ReadSource::Record);
                self.unserved(key)
            }
            Err(LoadError::PlanUnavailable) => {
                count_read_failure(ReadSource::Record);
                self.plan_unserved(key)
            }
        }
    }

    async fn find_and_serve(&self, credential: &Credential, gate: Option<&PublicIdGate>) -> Lookup {
        let deadline = Instant::now() + LOAD_DEADLINE;
        self.shared.budget.kick();
        let (found, outcome) = self
            .find(credential, cache_key(credential), deadline, gate)
            .await;
        count(credential.channel, outcome);
        self.serve(found, deadline).await
    }

    async fn serve(&self, found: Found, deadline: Instant) -> Lookup {
        match found {
            Found::Record(record) => {
                let observed = self.shared.budget.observe(deadline).await;
                let resolved = overlay(
                    record,
                    &observed,
                    self.shared.clock.now(),
                    &self.local_delta,
                    Some(self.shared.budget.reader()),
                );
                self.note_unpublished(&resolved, &observed);
                Lookup::Resolved(resolved)
            }
            Found::Unknown => Lookup::Unknown,
            Found::Expired => Lookup::Expired,
            Found::Unavailable => Lookup::Unavailable,
            Found::PlanUnavailable { stale } => Lookup::PlanUnavailable { stale },
            Found::Limited(refusal) => Lookup::Limited(refusal),
        }
    }
}

impl<L: RecordLoader, B: BudgetSource, C: UtcClock> ControlPlane for ControlCore<L, B, C> {
    fn recheck_admission(&self, resolved: Resolved) -> (Resolved, crate::admission::Snapshot) {
        let (observed, rates) = self.shared.budget.current();
        // The budget lock is released before overlay: its quota check may
        // re-enter BudgetReader after another request pruned an older cut.
        let resolved = overlay(
            resolved,
            &observed,
            self.shared.clock.now(),
            &self.local_delta,
            Some(self.shared.budget.reader()),
        );
        self.note_unpublished(&resolved, &observed);
        (resolved, rates)
    }

    fn attach_rate_limits(&self, rates: std::sync::Weak<crate::admission::RateLimits>) {
        self.shared.budget.subscribe(rates);
    }

    fn admission_snapshot(&self) -> crate::admission::Snapshot {
        self.shared
            .budget
            .reader()
            .snapshot()
            .map(Some)
            .ok_or(crate::journal::UnavailableReason::BudgetSnapshotStale)
    }

    async fn lookup(&self, credential: &Credential) -> Lookup {
        self.find_and_serve(credential, None).await
    }

    async fn lookup_gated(&self, credential: &Credential, gate: &PublicIdGate) -> Lookup {
        self.find_and_serve(credential, Some(gate)).await
    }

    async fn refresh(&self, credential: &Credential) -> Lookup {
        let deadline = Instant::now() + LOAD_DEADLINE;
        self.shared.budget.kick();
        let key = cache_key(credential);
        let (found, outcome) = self.reload(credential, key, deadline).await;
        count(credential.channel, outcome);
        self.serve(found, deadline).await
    }

    fn now(&self) -> DateTime<Utc> {
        self.shared.clock.now()
    }
}

/// A load slot, waited for in arrival order while [`MIN_READ`] of the
/// deadline is still left for the read.
async fn slot(slots: &Semaphore, deadline: Instant) -> Option<SemaphorePermit<'_>> {
    let latest = deadline.checked_sub(MIN_READ)?;
    tokio::time::timeout_at(latest, slots.acquire())
        .await
        .ok()?
        .ok()
}

/// One primary read; success and a definite "unknown" update both caches.
/// Every read of a record goes through here (request loads, refreshes,
/// background reads), so [`LastLoad`] is stamped here, with the send: only
/// for a record that can back a stale answer later ([`may_serve_stale`]).
/// A backend key, a record already past its hard deadline and an "unknown"
/// hold nothing a failed read could serve and are not counted.
pub(super) async fn read_primary<L: RecordLoader, B, C: UtcClock>(
    shared: &Shared<L, B, C>,
    credential: &Credential,
    key: Key,
    deadline: Instant,
) -> Result<Resolved, LoadError> {
    let sent = Instant::now();
    let progress = LoadProgress::default();
    let loaded = tokio::time::timeout_at(
        deadline,
        shared
            .loader
            .load(credential, sent, shared.clock.now(), &progress),
    )
    .await
    .unwrap_or_else(|_| Err(progress.timeout()));
    match &loaded {
        Ok(record) => {
            if may_serve_stale(record, Instant::now(), shared.clock.now()) {
                shared.last_load.note(sent);
            }
            shared.records.loaded(key, record.clone());
        }
        Err(LoadError::Unknown) => shared.records.unknown(key, sent),
        Err(LoadError::Unavailable | LoadError::PlanUnavailable) => {}
    }
    loaded
}

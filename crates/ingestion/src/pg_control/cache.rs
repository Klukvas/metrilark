//! Positive, negative and failure-backoff caches, keyed by
//! SHA-256(channel ‖ credential); no raw credential is ever stored.
//!
//! moka bounds memory by its own wall clock from insertion; every read also
//! checks the age from the request send by the tokio clock, which is what the
//! norms count (and what tests drive).
use crate::http::{CACHE_TTL, Credential, KeyChannel, Resolved, STALE_IF_ERROR_TTL};
use chrono::{DateTime, Utc};
use moka::sync::Cache;
use secrecy::ExposeSecret;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::time::Instant;

pub(crate) const POSITIVE_CAPACITY: u64 = 10_000;
pub(crate) const NEGATIVE_CAPACITY: u64 = 10_000;
/// A definite "unknown" answer is reused for this long from its send.
pub(crate) const NEGATIVE_TTL: Duration = Duration::from_secs(60);
/// After a failed load no request reads the key for this long: it is answered
/// at once from what is held, and background retries go on meanwhile. Shorter
/// than the smallest `Retry-After` of the 503 such a request gets (5 s less
/// 20 %), so a client that comes back when told finds the key readable.
pub(crate) const FAILURE_BACKOFF: Duration = Duration::from_secs(3);
/// Between background retries of a paused key. Also the whole pause of a core
/// without background slots, where only a request can read the key again.
pub(crate) const RETRY_INTERVAL: Duration = Duration::from_secs(1);
/// A pause is remembered this long from its last change, longer than it
/// lasts. While it is, the key is read again by one request at a time once
/// the pause has run out.
pub(crate) const PAUSE_MEMORY: Duration = Duration::from_secs(10);
/// A key loaded within this long counts as known: a failed read then
/// answers with its expiry, not as a cold miss.
pub(crate) const KNOWN_TTL: Duration = Duration::from_secs(3600);
pub(crate) const KNOWN_CAPACITY: u64 = 10_000;

pub(super) type Key = [u8; 32];

pub(super) fn cache_key(credential: &Credential) -> Key {
    let mut hasher = Sha256::new();
    hasher.update([match credential.channel {
        KeyChannel::Public => 1,
        KeyChannel::Backend => 2,
    }]);
    hasher.update(credential.expose_secret().as_bytes());
    hasher.finalize().into()
}

#[derive(Clone, Copy, Debug)]
struct Backoff {
    until: Instant,
    /// The next background retry may start from here on: one per
    /// [`RETRY_INTERVAL`], however much traffic the key gets.
    retry_at: Instant,
    plan_failure: bool,
}

#[derive(Clone, Copy)]
struct Known {
    sent: Instant,
    utc: DateTime<Utc>,
    channel: KeyChannel,
    hard_deadline: Option<DateTime<Utc>>,
}

/// The pause of a key as a request finds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Pause {
    /// No load of the key failed lately.
    None,
    /// A load failed: no request reads the key.
    Active,
    /// The pause has run out and no load has ended since: the key is read
    /// again by one request at a time ([`RecordCache::begin_probe`]).
    Over,
}

pub(super) struct RecordCache {
    positive: Cache<Key, Resolved>,
    negative: Cache<Key, Instant>,
    backoff: Cache<Key, Backoff>,
    /// The send of the last successful load; no record, no salt, no settings.
    known: Cache<Key, Known>,
    /// Keys being read again after their pause, one request each.
    probing: Mutex<HashSet<Key>>,
    /// Keys whose request load holds a failed-search reservation: one per
    /// key, so concurrent loads of one identifier never spend the prefix
    /// burst on pending units (ADR-0004 п. 5).
    gated: Mutex<HashSet<Key>>,
    /// Woken whenever a reservation holder of any key ends its load.
    gated_done: tokio::sync::Notify,
    /// Serializes every compare-and-update across the caches: loads of one
    /// key may end at once on different threads.
    order: Mutex<()>,
}

impl std::fmt::Debug for RecordCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RecordCache([redacted])")
    }
}

impl RecordCache {
    pub(super) fn new() -> Self {
        Self {
            positive: Cache::builder()
                .max_capacity(POSITIVE_CAPACITY)
                .time_to_live(STALE_IF_ERROR_TTL)
                .build(),
            negative: Cache::builder()
                .max_capacity(NEGATIVE_CAPACITY)
                .time_to_live(NEGATIVE_TTL)
                .build(),
            backoff: Cache::builder()
                .max_capacity(POSITIVE_CAPACITY)
                .time_to_live(PAUSE_MEMORY)
                .build(),
            known: Cache::builder()
                .max_capacity(KNOWN_CAPACITY)
                .time_to_live(KNOWN_TTL)
                .build(),
            probing: Mutex::new(HashSet::new()),
            gated: Mutex::new(HashSet::new()),
            gated_done: tokio::sync::Notify::new(),
            order: Mutex::new(()),
        }
    }

    /// Loaded within [`KNOWN_TTL`] by the tokio clock and not since unknown.
    pub(super) fn is_known(&self, key: &Key, now: Instant) -> bool {
        self.known
            .get(key)
            .is_some_and(|known| now.saturating_duration_since(known.sent) < KNOWN_TTL)
    }

    #[cfg(test)]
    pub(super) fn evict_records(&self) {
        self.positive.invalidate_all();
    }

    pub(super) fn positive(&self, key: &Key) -> Option<Resolved> {
        self.positive.get(key)
    }

    pub(super) fn is_known_unknown(&self, key: &Key, now: Instant) -> bool {
        self.negative
            .get(key)
            .is_some_and(|sent| now.saturating_duration_since(sent) < NEGATIVE_TTL)
    }

    /// A successful load: the newest send wins, the negative entry goes.
    /// Loads of one key are not single-flight and may end out of order: an
    /// "unknown" sent after this read (a revocation it did not see) keeps the
    /// record out.
    pub(super) fn loaded(&self, key: Key, record: Resolved) {
        let _order = self.order.lock().unwrap_or_else(PoisonError::into_inner);
        let revoked_later = self
            .negative
            .get(&key)
            .is_some_and(|sent| sent > record.fetched_at);
        if revoked_later {
            return;
        }
        self.negative.invalidate(&key);
        self.backoff.invalidate(&key);
        if self
            .known
            .get(&key)
            .is_none_or(|known| known.sent <= record.fetched_at)
        {
            self.known.insert(
                key,
                Known {
                    sent: record.fetched_at,
                    utc: record.fetched_at_utc,
                    channel: record.key_channel,
                    hard_deadline: super::lifetime::hard_deadline(&record),
                },
            );
        }
        let newer = self
            .positive
            .get(&key)
            .is_none_or(|cached| cached.fetched_at <= record.fetched_at);
        if newer {
            self.positive.insert(key, record);
        }
    }

    /// A definite "unknown": the positive entry goes, so a later failure can
    /// never serve a revoked identifier as stale. An answer older than the
    /// held record (sent before it, ended after it) changes nothing.
    pub(super) fn unknown(&self, key: Key, sent: Instant) {
        let _order = self.order.lock().unwrap_or_else(PoisonError::into_inner);
        // The mark outlives the record, so it decides even after moka
        // dropped the record.
        let loaded_later = self.known.get(&key).is_some_and(|known| known.sent > sent)
            || self
                .positive
                .get(&key)
                .is_some_and(|cached| cached.fetched_at > sent);
        if loaded_later {
            return;
        }
        self.positive.invalidate(&key);
        self.backoff.invalidate(&key);
        self.known.invalidate(&key);
        if self.negative.get(&key).is_none_or(|known| known <= sent) {
            self.negative.insert(key, sent);
        }
    }

    /// Drops the record sent at `sent`, and only that one: a newer record a
    /// concurrent load has just put in its place stays.
    pub(super) fn forget(&self, key: &Key, sent: Instant) {
        let _order = self.order.lock().unwrap_or_else(PoisonError::into_inner);
        if self
            .positive
            .get(key)
            .is_some_and(|cached| cached.fetched_at == sent)
        {
            self.positive.invalidate(key);
        }
    }

    /// Pauses the key until `until`; a background retry may start at `retry_at`.
    pub(super) fn failed(&self, key: Key, until: Instant, retry_at: Instant, plan_failure: bool) {
        let _order = self.order.lock().unwrap_or_else(PoisonError::into_inner);
        self.backoff.insert(
            key,
            Backoff {
                until,
                retry_at,
                plan_failure,
            },
        );
    }

    pub(super) fn plan_failure(&self, key: &Key) -> bool {
        self.backoff
            .get(key)
            .is_some_and(|backoff| backoff.plan_failure)
    }

    /// A loaded plan's original send is retained without its salts or settings.
    pub(super) fn auth_expired(&self, key: &Key, now: DateTime<Utc>) -> bool {
        self.known.get(key).is_some_and(|known| {
            now < known.utc
                || known.hard_deadline.is_some_and(|until| now >= until)
                || (known.channel == KeyChannel::Backend
                    && (Instant::now().saturating_duration_since(known.sent) >= CACHE_TTL
                        || now.signed_duration_since(known.utc)
                            >= chrono::Duration::from_std(CACHE_TTL)
                                .unwrap_or(chrono::Duration::MAX)))
        })
    }

    pub(super) fn plan_expired(&self, key: &Key, now: DateTime<Utc>) -> Option<bool> {
        self.known.get(key).map(|known| {
            Instant::now().saturating_duration_since(known.sent) >= STALE_IF_ERROR_TTL
                || now.signed_duration_since(known.utc)
                    >= chrono::Duration::from_std(STALE_IF_ERROR_TTL)
                        .unwrap_or(chrono::Duration::MAX)
        })
    }

    pub(super) fn pause(&self, key: &Key, now: Instant) -> Pause {
        match self.backoff.get(key) {
            None => Pause::None,
            Some(backoff) if now < backoff.until => Pause::Active,
            Some(_) => Pause::Over,
        }
    }

    /// Whether a background retry of a paused key may start now.
    pub(super) fn retry_due(&self, key: &Key, now: Instant) -> bool {
        self.backoff
            .get(key)
            .is_some_and(|backoff| now < backoff.until && now >= backoff.retry_at)
    }

    /// A background retry has started: the next one is an interval away.
    /// Changes nothing when the retry has already ended the pause.
    pub(super) fn retry_started(&self, key: Key, now: Instant) {
        let _order = self.order.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(backoff) = self.backoff.get(&key) {
            let retry_at = backoff.retry_at.max(now + RETRY_INTERVAL);
            self.backoff.insert(
                key,
                Backoff {
                    retry_at,
                    ..backoff
                },
            );
        }
    }

    /// Makes the caller the one request that reads the key again after its
    /// pause; `false` while another one is. Paired with [`Self::end_probe`].
    pub(super) fn begin_probe(&self, key: Key) -> bool {
        self.probing().insert(key)
    }

    pub(super) fn end_probe(&self, key: &Key) {
        self.probing().remove(key);
    }

    pub(super) fn begin_gated(&self, key: Key) -> bool {
        self.gated
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key)
    }

    pub(super) fn end_gated(&self, key: &Key) {
        // A single insert or remove: a poisoned set is intact.
        self.gated
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(key);
        self.gated_done.notify_waiters();
    }

    pub(super) fn is_gated(&self, key: &Key) -> bool {
        self.gated
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(key)
    }

    pub(super) fn gated_done(&self) -> &tokio::sync::Notify {
        &self.gated_done
    }

    fn probing(&self) -> MutexGuard<'_, HashSet<Key>> {
        // Every write is a single insert or remove: a poisoned set is intact.
        self.probing.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

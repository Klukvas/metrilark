//! Raw addresses live only on the stack. Cache keys use a separate random
//! process key, never the visitor salt, and carry no project identifiers.
use super::{
    bucket::{Bucket, Limit},
    nominal,
};
use hmac::{Hmac, Mac};
use moka::{policy::EvictionPolicy, sync::Cache};
use rand::RngCore;
use sha2::Sha256;
use std::{
    collections::{HashMap, VecDeque},
    net::IpAddr,
    sync::Arc,
    time::Duration,
};
mod slots;
pub(super) use slots::Slots;
use tokio::time::Instant;
use uuid::Uuid;

pub(super) const PREFIX_CAPACITY: u64 = 100_000;
const ROTATION: Duration = Duration::from_secs(3600);
const IDLE: Duration = Duration::from_secs(120);
type Digest = [u8; 32];

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct Key {
    digest: Digest,
    environment: Option<Uuid>,
}
#[derive(Clone)]
struct Entry {
    bucket: Bucket,
    seen: Instant,
    revision: u64,
    identity: u64,
    generation: u64,
    _slot: Arc<slots::Slot>,
}
struct Transition {
    revision: u64,
    at: Instant,
    integral: f64,
    scale: f64,
}
pub(super) struct Prefixes {
    cache: Cache<Key, Entry>,
    pinned: HashMap<Key, Entry>,
    next_identity: u64,
    pub slots: Arc<Slots>,
    transitions: VecDeque<Transition>,
    revision: u64,
    current: Digest,
    previous: Option<Digest>,
    rotated: std::time::Instant,
    rotation: Duration,
    capacity: u64,
    idle: Duration,
    request_limit: fn(Option<u64>) -> Limit,
    pub overflow: Bucket,
}
impl Prefixes {
    pub fn new(capacity: u64, now: Instant) -> Self {
        Self::with_policy(
            capacity,
            now,
            IDLE,
            |live| nominal::IP_REQUEST.limit(live),
            nominal::OVERFLOW.limit(None),
            Slots::new(capacity),
        )
    }
    pub fn failed(
        capacity: u64,
        now: Instant,
        slots: Arc<Slots>,
        request_limit: fn(Option<u64>) -> Limit,
    ) -> Self {
        // Retain a whole burst's debt (tokens 5 / (20/hour) = 900 s, public
        // identifiers 20 / (60/hour) = 1200 s), including unavailable sampler
        // periods; 120 s TTI would forgive that debt.
        Self::with_policy(
            capacity,
            now,
            Duration::from_secs(3600),
            request_limit,
            request_limit(None),
            slots,
        )
    }
    fn with_policy(
        capacity: u64,
        now: Instant,
        idle: Duration,
        request_limit: fn(Option<u64>) -> Limit,
        overflow: Limit,
        slots: Arc<Slots>,
    ) -> Self {
        Self {
            cache: Cache::builder()
                .max_capacity(capacity)
                .time_to_idle(idle)
                .eviction_policy(EvictionPolicy::lru())
                .eviction_listener(|_, entry: Entry, cause| {
                    if cause != moka::notification::RemovalCause::Replaced {
                        entry._slot.removed(entry.generation);
                    }
                })
                .build(),
            pinned: HashMap::new(),
            next_identity: 0,
            slots,
            transitions: VecDeque::new(),
            revision: 0,
            current: random_key(),
            previous: None,
            rotated: std::time::Instant::now(),
            rotation: ROTATION,
            capacity,
            idle,
            request_limit,
            overflow: Bucket::new(overflow, now),
        }
    }
    pub(super) fn rotate(&mut self, now: std::time::Instant) {
        let age = now.saturating_duration_since(self.rotated);
        if age >= self.rotation {
            self.previous = (age < self.rotation * 2).then_some(self.current);
            self.current = random_key();
            self.rotated = now
                - Duration::from_nanos(
                    u64::try_from(age.as_nanos() % self.rotation.as_nanos())
                        .expect("hour remainder fits u64"),
                );
        }
    }
    pub(super) fn next_rotation(&self) -> std::time::Instant {
        self.rotated + self.rotation
    }
    pub(super) fn resize(&mut self, scale: f64, now: Instant, integral: f64) {
        // Replaying the short policy history on use preserves clamp order
        // without touching LRU recency or TTI for up to 100k idle entries.
        self.revision += 1;
        self.transitions.push_back(Transition {
            revision: self.revision,
            at: now,
            integral,
            scale,
        });
        while self
            .transitions
            .front()
            .is_some_and(|change| now.saturating_duration_since(change.at) > self.idle)
        {
            self.transitions.pop_front();
        }
        self.overflow =
            self.overflow
                .at_integral(self.overflow.limit.rescaled(scale), now, integral);
    }
    fn entry(&self, key: &Key) -> Option<Entry> {
        self.pinned
            .get(key)
            .cloned()
            .or_else(|| self.cache.get(key))
    }
    fn cached(&self, key: &Key, now: Instant) -> Option<Bucket> {
        let entry = self.entry(key)?;
        if !self.pinned.contains_key(key) && now.saturating_duration_since(entry.seen) >= self.idle
        {
            self.cache.invalidate(key);
            return None;
        }
        let mut bucket = entry.bucket;
        for change in self
            .transitions
            .iter()
            .filter(|change| change.revision > entry.revision)
        {
            bucket = bucket.at_integral(
                bucket.limit.rescaled(change.scale),
                change.at,
                change.integral,
            );
        }
        Some(bucket)
    }
    pub fn keys(&mut self, ip: IpAddr, environment: Option<Uuid>) -> (Key, Option<Key>) {
        self.rotate(std::time::Instant::now());
        let key = |secret: &Digest| Key {
            digest: hash(secret, ip),
            environment,
        };
        (key(&self.current), self.previous.as_ref().map(key))
    }
    pub fn get(
        &mut self,
        ip: Option<IpAddr>,
        environment: Option<Uuid>,
        now: Instant,
        integral: f64,
    ) -> Option<(Key, Bucket)> {
        self.rotate(std::time::Instant::now());
        let ip = ip?;
        let current = Key {
            digest: hash(&self.current, ip),
            environment,
        };
        if let Some(bucket) = self.cached(&current, now) {
            return Some((current, bucket));
        }
        // Ordinary cache hits need only the current HMAC. Diagnostics already
        // computed both generations to recognize overflow membership.
        let previous = self.previous.map(|secret| Key {
            digest: hash(&secret, ip),
            environment,
        });
        self.previous_or_insert(current, previous, now, integral, true)
    }
    /// Where a request of `ip` would be charged, without creating an entry
    /// (a held one is read, which refreshes its recency): a held prefix bucket, the shared overflow bucket (no address,
    /// or no room for a new prefix), or a fresh prefix that starts full.
    pub fn peek(&mut self, ip: Option<IpAddr>, now: Instant) -> Peeked {
        self.rotate(std::time::Instant::now());
        let Some(ip) = ip else {
            return Peeked::Overflow;
        };
        let current = Key {
            digest: hash(&self.current, ip),
            environment: None,
        };
        if let Some(bucket) = self.cached(&current, now) {
            return Peeked::Prefix(bucket);
        }
        if let Some(secret) = self.previous {
            let old = Key {
                digest: hash(&secret, ip),
                environment: None,
            };
            if let Some(bucket) = self.cached(&old, now) {
                return Peeked::Prefix(bucket);
            }
        }
        self.cache.run_pending_tasks();
        if self.slots.full() || self.cache.entry_count() >= self.capacity {
            Peeked::Overflow
        } else {
            Peeked::Fresh
        }
    }
    pub fn get_or_insert_keys(
        &mut self,
        keys: Option<(Key, Option<Key>)>,
        now: Instant,
        integral: f64,
        insert: bool,
    ) -> Option<(Key, Bucket)> {
        let (digest, previous) = keys?;
        if let Some(buckets) = self.cached(&digest, now) {
            return Some((digest, buckets));
        }
        self.previous_or_insert(digest, previous, now, integral, insert)
    }
    fn previous_or_insert(
        &mut self,
        digest: Key,
        previous: Option<Key>,
        now: Instant,
        integral: f64,
        insert: bool,
    ) -> Option<(Key, Bucket)> {
        if let Some(old) = previous
            && let Some(buckets) = self.cached(&old, now)
        {
            let mut entry = self.entry(&old).expect("located prefix");
            let pinned = self.pinned.remove(&old).is_some();
            entry.generation = entry._slot.generation();
            self.cache.invalidate(&old);
            self.cache.run_pending_tasks();
            entry.bucket = buckets.clone();
            entry.seen = now;
            entry.revision = self.revision;
            if pinned {
                self.pinned.insert(digest, entry.clone());
            }
            self.cache.insert(digest, entry);
            return Some((digest, buckets));
        }
        // Admission is serialized by the owner. Flush pending maintenance so
        // insert buffering cannot exceed the hard bound or bypass overflow.
        self.cache.run_pending_tasks();
        if !insert || self.slots.full() || self.cache.entry_count() >= self.capacity {
            return None;
        }
        let buckets = Bucket::at_scale(
            if digest.environment.is_some() {
                nominal::IP_EVENTS.limit(None)
            } else {
                (self.request_limit)(None)
            },
            now,
            integral,
        );
        self.put_at(digest, buckets.clone(), now)
            .then_some((digest, buckets))
    }
    #[cfg(test)]
    pub fn cache_size_for_test(&self) -> u64 {
        self.cache.run_pending_tasks();
        self.cache.entry_count()
    }
    pub fn put(&mut self, digest: Key, buckets: Bucket) {
        self.put_at(digest, buckets, Instant::now());
    }
    fn put_at(&mut self, digest: Key, bucket: Bucket, seen: Instant) -> bool {
        let entry = match self.entry(&digest) {
            Some(entry) => Entry {
                generation: entry._slot.generation(),
                bucket,
                seen,
                revision: self.revision,
                ..entry
            },
            None => {
                let Some(slot) = self.slots.acquire() else {
                    return false;
                };
                self.next_identity = self
                    .next_identity
                    .checked_add(1)
                    .expect("prefix identity exhaustion");
                Entry {
                    bucket,
                    seen,
                    revision: self.revision,
                    identity: self.next_identity,
                    generation: slot.generation(),
                    _slot: slot,
                }
            }
        };
        if self.pinned.contains_key(&digest) {
            self.pinned.insert(digest, entry.clone());
        }
        self.cache.insert(digest, entry);
        true
    }
    pub fn pin(&mut self, key: Key) -> u64 {
        let entry = self.entry(&key).expect("admitted prefix");
        let identity = entry.identity;
        if !self.pinned.contains_key(&key) {
            entry._slot.pin();
        }
        self.pinned.insert(key, entry);
        identity
    }
    pub fn pinned(&self, identity: u64, now: Instant) -> Option<(Key, Bucket)> {
        let key = self
            .pinned
            .iter()
            .find_map(|(key, entry)| (entry.identity == identity).then_some(*key))?;
        self.cached(&key, now).map(|bucket| (key, bucket))
    }
    /// Only after the last pending owner left. Invalidation removes the key
    /// immediately; release its slot even if Moka still buffers an old clone.
    pub fn forget(&mut self, key: Key) {
        if let Some(entry) = self.entry(&key) {
            entry._slot.discard();
        }
        if let Some(entry) = self.pinned.remove(&key) {
            entry._slot.unpin();
        }
        self.cache.invalidate(&key);
        self.cache.run_pending_tasks();
    }
    pub fn unpin(&mut self, identity: u64) {
        self.pinned.retain(|_, entry| {
            if entry.identity == identity {
                entry._slot.unpin();
                false
            } else {
                true
            }
        });
    }
    #[cfg(test)]
    pub fn evict_for_test(&self) {
        self.cache.invalidate_all();
        self.cache.run_pending_tasks();
    }
    pub fn maintain(&self) {
        self.cache.run_pending_tasks();
    }
}
fn random_key() -> Digest {
    let mut key = [0; 32];
    rand::rngs::OsRng.fill_bytes(&mut key);
    key
}
fn hash(key: &Digest, ip: IpAddr) -> Digest {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("fixed HMAC key size");
    match ip {
        IpAddr::V4(ip) => {
            mac.update(&[4]);
            mac.update(&ip.octets()[..3]);
        }
        IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
            Some(ip) => {
                mac.update(&[4]);
                mac.update(&ip.octets()[..3]);
            }
            None => {
                mac.update(&[6]);
                mac.update(&ip.octets()[..6]);
            }
        },
    }
    mac.finalize().into_bytes().into()
}
#[cfg(test)]
mod tests;

/// The answer of [`Prefixes::peek`].
pub enum Peeked {
    Prefix(Bucket),
    Overflow,
    Fresh,
}

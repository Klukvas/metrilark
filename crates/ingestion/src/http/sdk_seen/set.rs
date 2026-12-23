//! Bounded set of seen SDK versions (data-model: ≤ 100_000 keys).
use super::parse::SdkVersion;
use crate::SourceClass;
use std::sync::{Mutex, PoisonError};
use uuid::Uuid;

pub const MAX_SET_KEYS: usize = 100_000;

/// One key of `sdk_version_seen` held between flushes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SdkSeenKey {
    pub project_id: Uuid,
    pub environment_id: Uuid,
    pub source_class: SourceClass,
    pub version: SdkVersion,
}
impl PartialOrd for SdkSeenKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for SdkSeenKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (
            self.project_id,
            self.environment_id,
            self.source_class.as_str(),
            self.version,
        )
            .cmp(&(
                other.project_id,
                other.environment_id,
                other.source_class.as_str(),
                other.version,
            ))
    }
}

pub struct SdkSeenSet {
    inner: Mutex<Inner>,
    max_keys: usize,
}

#[derive(Default)]
struct Inner {
    keys: std::collections::BTreeSet<SdkSeenKey>,
    closed: bool,
}

impl std::fmt::Debug for SdkSeenSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SdkSeenSet([redacted])")
    }
}

impl Default for SdkSeenSet {
    fn default() -> Self {
        Self::new()
    }
}

impl SdkSeenSet {
    pub fn new() -> Self {
        Self::with_limit(MAX_SET_KEYS)
    }

    pub fn with_limit(max_keys: usize) -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            max_keys,
        }
    }

    /// Inserts `key` when there is room. Overflow increments
    /// `sdk_seen_overflow_total` and leaves the set unchanged.
    pub fn observe(&self, key: SdkSeenKey) {
        let mut inner = self.lock();
        if inner.closed {
            return;
        }
        if inner.keys.contains(&key) {
            return;
        }
        if inner.keys.len() >= self.max_keys {
            metrics::counter!("sdk_seen_overflow_total").increment(1);
            return;
        }
        inner.keys.insert(key);
    }

    /// Takes up to `limit` keys (sorted) for one report; remainder stays.
    pub fn take(&self, limit: usize) -> Vec<SdkSeenKey> {
        let mut inner = self.lock();
        if inner.keys.len() <= limit {
            return std::mem::take(&mut inner.keys).into_iter().collect();
        }
        let taken: Vec<_> = inner.keys.iter().copied().take(limit).collect();
        for key in &taken {
            inner.keys.remove(key);
        }
        taken
    }

    /// Puts refused rows back so the next hour merges them.
    pub fn restore(&self, rows: Vec<SdkSeenKey>) {
        let mut inner = self.lock();
        if inner.closed {
            return;
        }
        for key in rows {
            if inner.keys.len() >= self.max_keys {
                metrics::counter!("sdk_seen_overflow_total").increment(1);
                break;
            }
            inner.keys.insert(key);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.lock().keys.is_empty()
    }

    /// Shutdown: further observes are ignored; leftover keys are dropped.
    pub fn close(&self) -> usize {
        let mut inner = self.lock();
        inner.closed = true;
        let left = inner.keys.len();
        inner.keys.clear();
        left
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::sdk_seen::SdkVersion;

    fn key(n: u128) -> SdkSeenKey {
        SdkSeenKey {
            project_id: Uuid::from_u128(n),
            environment_id: Uuid::from_u128(n + 1),
            source_class: SourceClass::PublicBrowser,
            version: SdkVersion {
                sdk_name: "browser",
                major: 1,
                minor: 0,
                patch: 0,
            },
        }
    }

    #[test]
    fn overflow_does_not_grow_the_set() {
        let set = SdkSeenSet::with_limit(2);
        set.observe(key(1));
        set.observe(key(2));
        set.observe(key(3));
        assert_eq!(set.take(10).len(), 2);
    }

    #[test]
    fn empty_take_and_restore_round_trip() {
        let set = SdkSeenSet::new();
        assert!(set.take(10).is_empty());
        set.restore(vec![key(1)]);
        assert_eq!(set.take(10), vec![key(1)]);
    }
}

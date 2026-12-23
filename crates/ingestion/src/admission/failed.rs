//! Failed searches of diagnostic tokens and public identifiers (ADR-0004
//! п. 5); no raw token, identifier or IP is stored here. One limiter per kind,
//! each with its own prefix and service buckets.
use super::{
    AdmissionSnapshot, RateLimits, Refusal, Scope,
    bucket::Bucket,
    check,
    nominal::FailedPolicy,
    prefix::{PREFIX_CAPACITY, Prefixes, Slots},
};
use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Arc, PoisonError},
    time::Duration,
};
use tokio::time::Instant;
use uuid::Uuid;
mod overflow;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct TokenHash {
    pub digest: [u8; 32],
    pub project: Uuid,
    pub environment: Uuid,
    pub source: &'static str,
}
/// A search refused before it was sent: 429 `ip_prefix` for the prefix, 503
/// for the shared service bucket.
#[derive(Clone, Copy, Debug)]
pub enum FailedLookupRefusal {
    Prefix(Refusal),
    Service,
}
impl FailedLookupRefusal {
    pub(crate) const fn scope_label(self) -> &'static str {
        match self {
            Self::Prefix(_) => "ip_prefix",
            Self::Service => "service",
        }
    }
}
/// Which failure budget a search spends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LookupKind {
    DiagnosticToken,
    PublicId,
    BackendKey,
}
impl LookupKind {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::DiagnosticToken => "diagnostic_token",
            Self::PublicId => "public_id",
            Self::BackendKey => "backend_key",
        }
    }
}
/// `ingest_failed_lookup_refusals_total{kind, scope}`: a search refused by its
/// failure budget before it was sent. Closed labels only.
pub(crate) const REFUSALS_TOTAL: &str = "ingest_failed_lookup_refusals_total";
pub(crate) fn count_refusal(kind: LookupKind, refusal: FailedLookupRefusal) {
    metrics::counter!(
        REFUSALS_TOTAL,
        "kind" => kind.label(),
        "scope" => refusal.scope_label()
    )
    .increment(1);
}
pub(super) struct FailedLookups {
    policy: FailedPolicy,
    prefixes: Prefixes,
    service: Bucket,
    pending: HashMap<Option<u64>, usize>,
    service_pending: usize,
    overflow: overflow::Overflow,
}
impl FailedLookups {
    pub fn new(capacity: u64, now: Instant, slots: Arc<Slots>, policy: FailedPolicy) -> Self {
        Self {
            policy,
            prefixes: Prefixes::failed(capacity.min(PREFIX_CAPACITY), now, slots, policy.prefix),
            service: Bucket::new(policy.service.limit(None), now),
            pending: HashMap::new(),
            service_pending: 0,
            overflow: overflow::Overflow::default(),
        }
    }
    pub fn resize(&mut self, scale: f64, now: Instant, integral: f64) {
        self.prefixes.resize(scale, now, integral);
        self.overflow.advance(self.prefixes.overflow.debt);
        self.service = self
            .service
            .at_integral(self.service.limit.rescaled(scale), now, integral);
    }
    pub fn rotate(&mut self, now: std::time::Instant) {
        self.prefixes.rotate(now);
    }
    pub fn maintain(&self) {
        self.prefixes.maintain();
    }
    fn reserve(
        &mut self,
        ip: Option<IpAddr>,
        live: Option<u64>,
        integral: f64,
        now: Instant,
    ) -> Result<(Option<u64>, Option<u64>), FailedLookupRefusal> {
        let overflow =
            self.prefixes
                .overflow
                .at_integral((self.policy.prefix)(live), now, integral);
        self.overflow.advance(overflow.debt);
        self.prefixes.overflow = overflow;
        // Only a prefix with an outstanding accepted overflow search/debit is
        // tied to the shared bucket. New prefixes can occupy reclaimed slots.
        let keys = ip.map(|ip| self.prefixes.keys(ip, None));
        let member =
            keys.is_some_and(|(current, previous)| self.overflow.contains(current, previous));
        let prefix = self
            .prefixes
            .get_or_insert_keys(keys, now, integral, !member);
        let identity = prefix.as_ref().map(|(key, _)| self.prefixes.pin(*key));
        let next = prefix
            .as_ref()
            .map_or_else(
                || self.prefixes.overflow.clone(),
                |(_, bucket)| bucket.clone(),
            )
            .at_integral((self.policy.prefix)(live), now, integral);
        let pending = self.pending.get(&identity).copied().unwrap_or(0);
        let prefix_check =
            check(&next.debit(pending), 1, Scope::IpPrefix).map_err(|mut refusal| {
                refusal.retry_after = next.debit(pending).retry_bounded(1, 180);
                FailedLookupRefusal::Prefix(refusal)
            });
        let service = self
            .service
            .at_integral(self.policy.service.limit(live), now, integral);
        let result = prefix_check.and_then(|()| {
            if service.debit(self.service_pending).accepts(1) {
                Ok(())
            } else {
                Err(FailedLookupRefusal::Service)
            }
        });
        let empty = next.debt == 0.0;
        if let Some((key, _)) = &prefix {
            self.prefixes.put(*key, next);
        } else {
            self.prefixes.overflow = next;
        }
        self.service = service;
        if let Err(error) = result {
            if pending == 0
                && let Some(identity) = identity
            {
                self.prefixes.unpin(identity);
                if empty && let Some((key, _)) = prefix {
                    self.prefixes.forget(key);
                }
            }
            return Err(error);
        }
        let overflow_identity = if prefix.is_none() {
            keys.map(|(current, _)| self.overflow.reserve(current))
        } else {
            None
        };
        self.pending.insert(identity, pending + 1);
        self.service_pending += 1;
        Ok((identity, overflow_identity))
    }
    fn finish(
        &mut self,
        identity: Option<u64>,
        overflow_identity: Option<u64>,
        failed: bool,
        live: Option<u64>,
        integral: f64,
        now: Instant,
    ) {
        let prefix = identity.map(|id| {
            self.prefixes
                .pinned(id, now)
                .expect("pending identity is pinned")
        });
        let mut next = prefix
            .as_ref()
            .map_or_else(
                || self.prefixes.overflow.clone(),
                |(_, bucket)| bucket.clone(),
            )
            .at_integral((self.policy.prefix)(live), now, integral);
        if identity.is_none() {
            self.overflow.advance(next.debt);
        }
        self.service = self
            .service
            .at_integral(self.policy.service.limit(live), now, integral);
        if failed {
            next = next.debit(1);
            self.service = self.service.debit(1);
        }
        let empty = next.debt == 0.0;
        if let Some((key, _)) = &prefix {
            self.prefixes.put(*key, next);
        } else {
            self.prefixes.overflow = next;
        }
        let pending = self
            .pending
            .get_mut(&identity)
            .expect("owned pending reservation");
        *pending -= 1;
        if *pending == 0 {
            self.pending.remove(&identity);
            if let Some(identity) = identity {
                self.prefixes.unpin(identity);
                if empty && let Some((key, _)) = prefix {
                    self.prefixes.forget(key);
                }
            }
        }
        if identity.is_none() {
            self.overflow.finish(overflow_identity, failed);
        }
        self.service_pending -= 1;
    }
}
/// Pending is separate from completed debt: releasing a slow successful lookup
/// must never refund a different failure that arrived while it was awaiting CP.
///
/// An armed permit counts as a failure unless released: a client that
/// disconnects while its primary search is in flight cancels the request
/// before any outcome, and with a live lookup that must not become a free
/// probe. A diagnostic permit is armed from its reservation; a public
/// identifier permit only once its read is sent (ADR-0004 п. 5), so a
/// request cancelled while it waits for a load slot spends nothing.
pub struct FailedLookupPermit {
    rates: Arc<RateLimits>,
    kind: LookupKind,
    identity: Option<u64>,
    overflow_identity: Option<u64>,
    failed: bool,
}
impl FailedLookupPermit {
    /// The search is sent: from here a cancellation spends the budget.
    pub fn arm(&mut self) {
        self.failed = true;
    }
    /// The search ended in a failure that spends the budget.
    pub fn failed(mut self) {
        self.failed = true;
    }
    /// The search ended without spending the budget (a known token or
    /// project, the closed stub, CP unavailable, or a cache that answered).
    pub fn released(mut self) {
        self.failed = false;
    }
}
impl std::fmt::Debug for FailedLookupPermit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FailedLookupPermit([redacted])")
    }
}
impl Drop for FailedLookupPermit {
    fn drop(&mut self) {
        let mut state = self.rates.0.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        state.advance_scale(now);
        let live = state.scale.n_live;
        let integral = state.scale.integral;
        state.failed_lookups(self.kind).finish(
            self.identity,
            self.overflow_identity,
            self.failed,
            live,
            integral,
            now,
        );
    }
}
/// Unknown token hashes for 60 s, bounded LRU; the public identifier one is
/// the control-plane adapter's.
pub(super) fn unknown_tokens() -> moka::sync::Cache<TokenHash, Instant> {
    moka::sync::Cache::builder()
        .max_capacity(10_000)
        .time_to_live(Duration::from_secs(60))
        .eviction_policy(moka::policy::EvictionPolicy::lru())
        .build()
}
impl RateLimits {
    pub(crate) fn reserve_diagnostic(
        self: &Arc<Self>,
        ip: Option<IpAddr>,
        snapshot: Option<&AdmissionSnapshot>,
    ) -> Result<FailedLookupPermit, FailedLookupRefusal> {
        let mut permit = self.reserve_failed(LookupKind::DiagnosticToken, ip, snapshot)?;
        permit.arm();
        Ok(permit)
    }
    /// Checked before a search is sent: a reservation holds a unit of both
    /// buckets until the permit ends, so concurrent searches cannot overrun
    /// the burst while they await the control plane. The permit is unarmed.
    pub(crate) fn reserve_failed(
        self: &Arc<Self>,
        kind: LookupKind,
        ip: Option<IpAddr>,
        snapshot: Option<&AdmissionSnapshot>,
    ) -> Result<FailedLookupPermit, FailedLookupRefusal> {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        state.observe(snapshot, now);
        let live = state.scale.n_live;
        let integral = state.scale.integral;
        let (identity, overflow_identity) = state
            .failed_lookups(kind)
            .reserve(ip, live, integral, now)?;
        Ok(FailedLookupPermit {
            rates: self.clone(),
            kind,
            identity,
            overflow_identity,
            failed: false,
        })
    }
    pub(crate) fn token_unknown(&self, key: TokenHash) -> bool {
        let state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let cache = &state.unknown_tokens;
        let found = cache.get(&key).is_some_and(|at| {
            Instant::now().saturating_duration_since(at) < Duration::from_secs(60)
        });
        if !found {
            cache.invalidate(&key);
        }
        found
    }
    pub(crate) fn remember_unknown_token(&self, key: TokenHash) {
        let state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let cache = &state.unknown_tokens;
        // Flush buffered LRU maintenance under the owner lock: no concurrent
        // insertion can grow the visible cache beyond the configured bound.
        cache.run_pending_tasks();
        cache.insert(key, Instant::now());
        cache.run_pending_tasks();
    }
}

#[cfg(test)]
mod tests;

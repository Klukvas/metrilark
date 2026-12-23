//! The failed-search gate of public identifiers (ADR-0004 п. 5, 2-37) and, with
//! its own buckets, of backend keys (SEC-01).
//!
//! The HTTP layer hands it to the control-plane adapter with every public
//! lookup. Only the adapter knows whether its caches answer, so it reserves
//! right before a primary search that no cache answered and reports how the
//! search ended. A cache hit, positive or negative, never touches the gate.
use super::{AdmissionSnapshot, FailedLookupPermit, FailedLookupRefusal, LookupKind, RateLimits};
use std::{net::IpAddr, sync::Arc};

pub struct PublicIdGate {
    rates: Arc<RateLimits>,
    kind: LookupKind,
    ip: Option<IpAddr>,
    snapshot: Option<AdmissionSnapshot>,
}
impl std::fmt::Debug for PublicIdGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PublicIdGate([redacted])")
    }
}
impl PublicIdGate {
    pub(crate) fn new(
        rates: Arc<RateLimits>,
        ip: Option<IpAddr>,
        snapshot: Option<AdmissionSnapshot>,
    ) -> Self {
        Self::of_kind(LookupKind::PublicId, rates, ip, snapshot)
    }
    /// The same gate over the backend key buckets.
    pub(crate) fn backend(
        rates: Arc<RateLimits>,
        ip: Option<IpAddr>,
        snapshot: Option<AdmissionSnapshot>,
    ) -> Self {
        Self::of_kind(LookupKind::BackendKey, rates, ip, snapshot)
    }
    fn of_kind(
        kind: LookupKind,
        rates: Arc<RateLimits>,
        ip: Option<IpAddr>,
        snapshot: Option<AdmissionSnapshot>,
    ) -> Self {
        Self {
            rates,
            kind,
            ip,
            snapshot,
        }
    }
    pub(crate) fn kind(&self) -> LookupKind {
        self.kind
    }
    /// Before the search is sent. The permit spends the budget unless it is
    /// released: only a search that reached the control plane and found no
    /// project may end with [`FailedLookupPermit::failed`].
    ///
    /// A backend key first looks at the 0a bucket of its prefix, without
    /// debiting it: an empty one refuses the search before it takes a slot or
    /// reads the control plane. This runs only here, on a cache miss, so a key
    /// the adapter holds is never refused by the budget of its neighbours.
    pub fn reserve(&self) -> Result<FailedLookupPermit, FailedLookupRefusal> {
        if self.kind == LookupKind::BackendKey {
            self.rates
                .request_would_pass(self.ip, self.snapshot.as_ref())
                .map_err(FailedLookupRefusal::Prefix)?;
        }
        self.rates
            .reserve_failed(self.kind, self.ip, self.snapshot.as_ref())
    }
}

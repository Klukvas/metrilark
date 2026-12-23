//! Local admission, ADR-0004 §4–6. Only resolved tenant IDs enter maps.
//! Every 0b bucket is previewed under one lock, then all are debited or none.
mod bucket;
mod failed;
mod global;
pub use failed::{FailedLookupPermit, FailedLookupRefusal};
pub(crate) use failed::{LookupKind, TokenHash, count_refusal};
mod public_id;
pub use public_id::PublicIdGate;
mod nominal;
mod pipeline;
mod policy;
use policy::{check_hour, specifications};
mod prefix;
mod snapshot;
pub use snapshot::AdmissionSnapshot;
pub(crate) use snapshot::next_revision;
#[cfg(test)]
pub(crate) mod tests;
use crate::{
    http::{Resolved, Scope},
    journal::UnavailableReason,
    journal_pg::BudgetSnapshot,
};
use bucket::Bucket;
use prefix::{PREFIX_CAPACITY, Prefixes};
use std::{
    collections::{HashMap, VecDeque},
    net::IpAddr,
    sync::{Mutex, PoisonError},
};
use tokio::time::Instant;
use uuid::Uuid;

#[derive(Clone, Copy, Debug)]
pub struct Refusal {
    pub scope: Scope,
    pub retry_after: u16,
}
#[derive(Clone, Copy, Debug)]
pub enum EventRefusal {
    Rate(Refusal),
    Global,
    Snapshot,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Key {
    Project(Uuid),
    Organization(Uuid),
    Staging(Uuid),
    OrganizationStaging(Uuid),
    Diagnostic(Uuid),
}
struct State {
    prefixes: Prefixes,
    failed: failed::FailedLookups,
    failed_public_id: failed::FailedLookups,
    failed_backend_key: failed::FailedLookups,
    unknown_tokens: moka::sync::Cache<TokenHash, Instant>,
    buckets: HashMap<Key, Bucket>,
    hysteresis: HashMap<Uuid, bool>,
    organization_limits: HashMap<Uuid, nominal::Nominal>,
    diagnostics: HashMap<Uuid, VecDeque<(Instant, usize)>>,
    global: Bucket,
    scale: ScaleClock,
    latest_cut: Option<u64>,
    full_organizations: std::collections::HashSet<Uuid>,
}
pub struct RateLimits(Mutex<State>, Maintenance);
#[derive(Default)]
struct Maintenance {
    started: std::sync::atomic::AtomicBool,
    shutdown: std::sync::Arc<(Mutex<bool>, std::sync::Condvar)>,
}
impl Drop for Maintenance {
    fn drop(&mut self) {
        *self
            .shutdown
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = true;
        self.shutdown.1.notify_all();
    }
}
impl std::fmt::Debug for RateLimits {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RateLimits([redacted])")
    }
}
impl Default for RateLimits {
    fn default() -> Self {
        Self::new(PREFIX_CAPACITY)
    }
}
impl RateLimits {
    /// A synchronous publication handoff. This method only takes our mutex;
    /// it never accesses the sampler reader or any external adapter.
    pub(crate) fn invalidate_snapshot(&self, revision: u64) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if state.latest_cut.is_none_or(|cut| revision > cut) {
            let now = Instant::now();
            state.advance_scale(now);
            state.scale.observe(None, None, now);
            state.resize_scaled(now);
            state.latest_cut = Some(revision);
        }
    }
    pub(crate) fn observe_snapshot(&self, snapshot: &AdmissionSnapshot) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        state.observe(Some(snapshot), Instant::now());
    }

    pub(crate) fn start_maintenance(self: &std::sync::Arc<Self>) {
        if self
            .1
            .started
            .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            return;
        }
        let weak = std::sync::Arc::downgrade(self);
        let shutdown = self.1.shutdown.clone();
        std::thread::Builder::new()
            .name("admission-key-rotation".to_owned())
            .spawn(move || {
                loop {
                    let Some(rates) = weak.upgrade() else {
                        break;
                    };
                    let next = rates
                        .0
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .prefixes
                        .next_rotation();
                    drop(rates);
                    let stopped = shutdown.0.lock().unwrap_or_else(PoisonError::into_inner);
                    let (stopped, _) = shutdown
                        .1
                        .wait_timeout_while(
                            stopped,
                            next.saturating_duration_since(std::time::Instant::now()),
                            |stopped| !*stopped,
                        )
                        .unwrap_or_else(PoisonError::into_inner);
                    if *stopped {
                        break;
                    }
                    drop(stopped);
                    let Some(rates) = weak.upgrade() else {
                        break;
                    };
                    let mut state = rates.0.lock().unwrap_or_else(PoisonError::into_inner);
                    let now = std::time::Instant::now();
                    state.prefixes.rotate(now);
                    state.failed.rotate(now);
                    state.failed_public_id.rotate(now);
                    state.failed_backend_key.rotate(now);
                }
            })
            .expect("admission key rotation thread");
    }

    /// A table of this many prefixes, for tests of the full-table paths.
    #[cfg(test)]
    pub(crate) fn with_capacity(capacity: u64) -> Self {
        Self::new(capacity)
    }
    fn new(capacity: u64) -> Self {
        let now = Instant::now();
        let prefixes = Prefixes::new(capacity, now);
        let failed = failed::FailedLookups::new(
            capacity,
            now,
            prefixes.slots.clone(),
            nominal::FAILED_TOKEN,
        );
        let failed_public_id = failed::FailedLookups::new(
            capacity,
            now,
            prefixes.slots.clone(),
            nominal::FAILED_PUBLIC_ID,
        );
        let failed_backend_key = failed::FailedLookups::new(
            capacity,
            now,
            prefixes.slots.clone(),
            nominal::FAILED_BACKEND_KEY,
        );
        Self(
            Mutex::new(State {
                prefixes,
                failed,
                failed_public_id,
                failed_backend_key,
                unknown_tokens: failed::unknown_tokens(),
                buckets: HashMap::new(),
                hysteresis: HashMap::new(),
                organization_limits: HashMap::new(),
                diagnostics: HashMap::new(),
                global: Bucket::new(nominal::global(None), now),
                scale: ScaleClock::new(now),
                latest_cut: None,
                full_organizations: Default::default(),
            }),
            Maintenance::default(),
        )
    }
    pub fn request(
        &self,
        ip: Option<IpAddr>,
        snapshot: Option<&AdmissionSnapshot>,
    ) -> Result<(), Refusal> {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        state.observe(snapshot, now);
        let n_live = state.scale.n_live;
        let integral = state.scale.integral;
        let Some((digest, prefix)) = state.prefixes.get(ip, None, now, integral) else {
            let next =
                state
                    .prefixes
                    .overflow
                    .at_integral(nominal::OVERFLOW.limit(n_live), now, integral);
            let result = check(&next, 1, Scope::IpPrefix);
            state.prefixes.overflow = if result.is_ok() { next.debit(1) } else { next };
            return result;
        };
        let next = prefix.at_integral(nominal::IP_REQUEST.limit(n_live), now, integral);
        let result = check(&next, 1, Scope::IpPrefix);
        state
            .prefixes
            .put(digest, if result.is_ok() { next.debit(1) } else { next });
        result
    }
    /// Whether the 0a bucket of this caller would take one more request.
    /// Looks only: no debit and no new prefix entry (reading a held entry
    /// refreshes its recency, as `request` does). The failed-lookup gate asks
    /// it for a backend key that no cache holds, so a caller whose bucket is
    /// already empty costs no control-plane read (ADR-0004 п. 5); the debit
    /// stays after a failed lookup.
    pub fn request_would_pass(
        &self,
        ip: Option<IpAddr>,
        snapshot: Option<&AdmissionSnapshot>,
    ) -> Result<(), Refusal> {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        state.observe(snapshot, now);
        let n_live = state.scale.n_live;
        let integral = state.scale.integral;
        match state.prefixes.peek(ip, now) {
            prefix::Peeked::Fresh => Ok(()),
            prefix::Peeked::Prefix(bucket) => check(
                &bucket.at_integral(nominal::IP_REQUEST.limit(n_live), now, integral),
                1,
                Scope::IpPrefix,
            ),
            prefix::Peeked::Overflow => check(
                &state.prefixes.overflow.at_integral(
                    nominal::OVERFLOW.limit(n_live),
                    now,
                    integral,
                ),
                1,
                Scope::IpPrefix,
            ),
        }
    }
    /// A valid diagnostic token will call this same seam in 3-06; token
    /// parsing/reservation is deliberately absent from the current HTTP stub.
    pub fn events(
        &self,
        resolved: &Resolved,
        ip: Option<IpAddr>,
        count: usize,
        diagnostic: bool,
        snapshot: Option<&AdmissionSnapshot>,
    ) -> Result<(), EventRefusal> {
        self.events_if(resolved, ip, count, diagnostic, snapshot, true)
    }
    pub(crate) fn events_if(
        &self,
        resolved: &Resolved,
        ip: Option<IpAddr>,
        count: usize,
        diagnostic: bool,
        snapshot: Option<&AdmissionSnapshot>,
        commit: bool,
    ) -> Result<(), EventRefusal> {
        self.events_checked(resolved, ip, count, diagnostic, snapshot, commit, false)
            .map(|_| ())
    }
    pub(crate) fn events_current(
        &self,
        resolved: &Resolved,
        ip: Option<IpAddr>,
        count: usize,
        diagnostic: bool,
        snapshot: Option<&AdmissionSnapshot>,
        commit: bool,
    ) -> Result<bool, EventRefusal> {
        self.events_checked(resolved, ip, count, diagnostic, snapshot, commit, true)
    }
    #[allow(clippy::too_many_arguments)]
    fn events_checked(
        &self,
        resolved: &Resolved,
        ip: Option<IpAddr>,
        count: usize,
        diagnostic: bool,
        snapshot: Option<&AdmissionSnapshot>,
        commit: bool,
        require_current: bool,
    ) -> Result<bool, EventRefusal> {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        // Publication takes Budget -> Rate. Return before preview or debit,
        // then let HTTP recheck the complete budget/rate pair outside this lock.
        // The revision goes first: a cut that expired while waiting here must
        // yield to an already published successor, not refuse with a stale 503.
        if require_current
            && state
                .latest_cut
                .is_some_and(|latest| snapshot.is_none_or(|snapshot| snapshot.revision < latest))
        {
            return Ok(false);
        }
        if snapshot.is_some_and(|snapshot| now > snapshot.valid_until) {
            return Err(EventRefusal::Snapshot);
        }
        if count == 0 {
            return Ok(true);
        }
        let plan = state.preview(resolved, ip, count, diagnostic, snapshot, now)?;
        if commit {
            state.commit(plan, resolved.tenant.project_id, count, diagnostic, now)?;
        }
        Ok(true)
    }
}
fn check(bucket: &Bucket, count: usize, scope: Scope) -> Result<(), Refusal> {
    if bucket.accepts(count) {
        Ok(())
    } else {
        Err(Refusal {
            scope,
            retry_after: bucket.retry(count),
        })
    }
}
/// Shared immutable sampler cut used synchronously at 0b. A production adapter
/// must return an error when its cut expired during a slow body read.
pub type Snapshot = Result<Option<AdmissionSnapshot>, UnavailableReason>;

/// Count from the complete fresh snapshot, including organizations with no
/// current traffic. A decrease/vanished organization resets the gauge too.
pub(crate) fn key_share_alert_count(snapshot: &BudgetSnapshot) -> usize {
    snapshot
        .organizations
        .keys()
        .filter(|organization| {
            crate::journal_pg::signals(snapshot, **organization).organization_key_permille >= 500
        })
        .count()
}
/// Global fill of the journal budgets, once per fresh 2 s re-read (never per
/// request): four gauge writes. The limits are constants of the sampler, so a
/// rule can divide without a hardcoded copy of the byte figures.
fn observe_global_budget(global: &crate::journal_pg::GlobalBudget) {
    let limits = crate::budget_sampler::limits();
    metrics::gauge!("journal_unprocessed_bytes").set(global.unprocessed_bytes as f64);
    metrics::gauge!("journal_unprocessed_budget_bytes").set(limits.journal_bytes as f64);
    metrics::gauge!("journal_dedup_key_bytes").set(global.key_bytes as f64);
    metrics::gauge!("journal_dedup_key_budget_bytes").set(limits.key_bytes as f64);
}
pub(crate) fn observe_key_shares(snapshot: &AdmissionSnapshot) {
    // Sample wall time first: a scheduler pause may shorten, never extend,
    // the advertised lifetime of this monotonic sampler cut.
    let wall_now = chrono::Utc::now().timestamp_millis() as f64 / 1000.0;
    let now = Instant::now();
    metrics::gauge!("ingest_organizations_key_share_warning")
        .set(key_share_alert_count(&snapshot.budget) as f64);
    observe_global_budget(&snapshot.budget.global);
    let remaining = if snapshot.valid_until >= now {
        snapshot.valid_until.duration_since(now).as_secs_f64()
    } else {
        -now.duration_since(snapshot.valid_until).as_secs_f64()
    };
    metrics::gauge!("ingest_key_share_snapshot_valid_until_timestamp_seconds")
        .set(wall_now + remaining);
}

struct ScaleClock {
    at: Instant,
    integral: f64,
    n_live: Option<u64>,
    fresh_until: Option<Instant>,
}
impl ScaleClock {
    fn new(at: Instant) -> Self {
        Self {
            at,
            integral: 0.0,
            n_live: None,
            fresh_until: None,
        }
    }
    fn advance(&mut self, now: Instant) {
        let known_until = self.fresh_until.unwrap_or(self.at).max(self.at).min(now);
        self.integral += known_until.saturating_duration_since(self.at).as_secs_f64()
            * nominal::SCALE
            / self.n_live.unwrap_or(nominal::UNKNOWN_LIVE).max(1) as f64;
        self.integral += now.saturating_duration_since(known_until).as_secs_f64() * nominal::SCALE
            / nominal::UNKNOWN_LIVE as f64;
        self.at = now;
        if self.fresh_until.is_some_and(|until| now >= until) {
            self.n_live = None;
            self.fresh_until = None;
        }
    }
    fn observe(&mut self, n_live: Option<u64>, fresh_until: Option<Instant>, now: Instant) {
        self.advance(now);
        let is_fresh = fresh_until.is_some_and(|until| now <= until);
        self.n_live = if is_fresh { n_live } else { None };
        self.fresh_until = if is_fresh { fresh_until } else { None };
    }
}
impl State {
    fn failed_lookups(&mut self, kind: LookupKind) -> &mut failed::FailedLookups {
        match kind {
            LookupKind::DiagnosticToken => &mut self.failed,
            LookupKind::PublicId => &mut self.failed_public_id,
            LookupKind::BackendKey => &mut self.failed_backend_key,
        }
    }
    fn advance_scale(&mut self, now: Instant) {
        // Expiry itself is a policy transition, even if the next fresh cut
        // returns to the same live count before another request arrives.
        if let Some(until) = self.scale.fresh_until
            && until < now
        {
            self.scale.advance(until);
            self.resize_scaled(until);
        }
        self.scale.advance(now);
    }
    fn observe(&mut self, snapshot: Option<&AdmissionSnapshot>, now: Instant) {
        // Reclaim expired slots in both namespaces only at shared saturation.
        if self.prefixes.slots.full() {
            self.prefixes.maintain();
            self.failed.maintain();
            self.failed_public_id.maintain();
            self.failed_backend_key.maintain();
        }
        self.advance_scale(now);
        let Some(snapshot) = snapshot else {
            // An unversioned 0a observation may predate a publication while
            // waiting for this mutex. Versioned invalidations and expiry are
            // authoritative; absence alone cannot replace a known policy.
            self.scale.advance(now);
            self.resize_scaled(now);
            return;
        };
        let is_new = self.latest_cut.is_none_or(|cut| snapshot.revision > cut);
        if is_new {
            self.scale.observe(
                Some(snapshot.budget.global.n_live),
                Some(snapshot.valid_until),
                now,
            );
            // Both fields belong to one cut: select the final organization
            // policy before scaling, so no intermediate capacity clips debt.
            self.resize_organizations(snapshot, now);
            self.latest_cut = Some(snapshot.revision);
            self.full_organizations = snapshot
                .budget
                .organizations
                .keys()
                .copied()
                .filter(|organization| {
                    crate::journal_pg::signals(&snapshot.budget, *organization)
                        .organization_key_permille
                        >= 1000
                })
                .collect();
            self.hysteresis = snapshot
                .limited_organizations
                .iter()
                .map(|organization| (*organization, true))
                .collect();
        } else if self.latest_cut == Some(snapshot.revision) {
            self.scale.observe(
                Some(snapshot.budget.global.n_live),
                Some(snapshot.valid_until),
                now,
            );
        } else {
            self.scale.advance(now);
        }
        self.resize_scaled(now);
    }
    fn resize_scaled(&mut self, now: Instant) {
        let scale =
            nominal::SCALE / self.scale.n_live.unwrap_or(nominal::UNKNOWN_LIVE).max(1) as f64;
        if (self.global.limit.scale - scale).abs() < f64::EPSILON {
            return;
        }
        let integral = self.scale.integral;
        for bucket in self.buckets.values_mut() {
            if (bucket.limit.scale - scale).abs() >= f64::EPSILON {
                *bucket = bucket.at_integral(bucket.limit.rescaled(scale), now, integral);
            }
        }
        self.global = self
            .global
            .at_integral(nominal::global(self.scale.n_live), now, integral);
        self.prefixes.resize(scale, now, integral);
        self.failed.resize(scale, now, integral);
        self.failed_public_id.resize(scale, now, integral);
    }
    fn resize_organizations(&mut self, snapshot: &AdmissionSnapshot, now: Instant) {
        for (organization, base) in &self.organization_limits {
            let limited = snapshot.limited_organizations.contains(organization);
            if limited != self.hysteresis.get(organization).copied().unwrap_or(false)
                && let Some(bucket) = self.buckets.get_mut(&Key::Organization(*organization))
            {
                let nominal = if limited { nominal::KEY_SHARE } else { *base };
                *bucket =
                    bucket.at_integral(nominal.limit(self.scale.n_live), now, self.scale.integral);
            }
        }
    }
}

#[cfg(test)]
mod global_budget_gauges {
    use super::{AdmissionSnapshot, observe_key_shares};
    use crate::budget_sampler::limits;
    use crate::http::tests::recorder::CounterLog;
    use std::sync::Arc;
    use tokio::time::Instant;

    fn cut(unprocessed_bytes: u64, key_bytes: u64) -> AdmissionSnapshot {
        let mut budget = (*super::tests::snapshot(2, 0, None).budget).clone();
        budget.global.unprocessed_bytes = unprocessed_bytes;
        budget.global.key_bytes = key_bytes;
        AdmissionSnapshot::update(Arc::new(budget), &Default::default(), Instant::now())
    }

    #[test]
    fn global_fill_and_constant_budgets_are_published_per_reread() {
        let log = CounterLog::default();
        let _guard = metrics::set_default_local_recorder(&log);
        let l = limits();
        observe_key_shares(&cut(l.journal_bytes / 4, l.key_bytes / 5 * 4));
        assert_eq!(
            log.gauge("journal_unprocessed_bytes"),
            Some((l.journal_bytes / 4) as f64)
        );
        assert_eq!(
            log.gauge("journal_unprocessed_budget_bytes"),
            Some(l.journal_bytes as f64)
        );
        assert_eq!(
            log.gauge("journal_dedup_key_bytes"),
            Some((l.key_bytes / 5 * 4) as f64)
        );
        assert_eq!(
            log.gauge("journal_dedup_key_budget_bytes"),
            Some(l.key_bytes as f64)
        );
        observe_key_shares(&cut(0, 0));
        assert_eq!(log.gauge("journal_unprocessed_bytes"), Some(0.0));
        assert_eq!(log.gauge("journal_dedup_key_bytes"), Some(0.0));
    }

    #[test]
    fn publishing_the_gauges_does_not_change_the_warning_count() {
        let log = CounterLog::default();
        let _guard = metrics::set_default_local_recorder(&log);
        observe_key_shares(&super::tests::snapshot(2, 500, None));
        assert_eq!(
            log.gauge("ingest_organizations_key_share_warning"),
            Some(1.0)
        );
    }
}

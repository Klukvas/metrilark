//! Report admission: per organization, per user, per service (ADR-0004 §12,
//! capacity §1).
//!
//! Organization: 3 executing + 16 waiting (19 admitted). A user's own
//! executing reports across all organizations are capped separately, so one
//! account with many organizations cannot take the service slots of others.
//! The organization wait and the user wait share one 10 s deadline; an
//! overflow of the wait line or a timeout → 429 `rate_limited` with
//! `Retry-After` 5 and the scope that refused. Separate from ingestion
//! overload (different process / type).
//!
//! Permits are taken in one fixed order: organization admitted (no wait) →
//! user executing → user heavy → organization executing → service → heavy
//! (no wait). The user gate comes before the organization's executing slots
//! so that a request parked on its own user's cap holds no slot of the
//! organization: a user who fills their cap through organization B cannot
//! also park requests in organization A and starve its members. What is left
//! is the mirror case: a request waiting for organization executing holds
//! its user's slots, so members of one organization can delay only that
//! user's other reports, for at most the one deadline. A request waiting on a
//! gate holds no service or heavy permit.
//! Every permit is an owned RAII guard, so any exit (an error, the end of the
//! report, a dropped client connection cancelling the future) releases it.

use crate::error::ApiError;
use axum::http::StatusCode;
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};
use uuid::Uuid;

/// Concurrent reports executing for one organization.
pub const EXECUTING_PER_ORG: usize = 3;
/// Additional waiters allowed per organization (beyond those executing).
pub const QUEUED_PER_ORG: usize = 16;
/// Max time a waiter may block for executing slots (organization and user).
pub const WAIT_SECS: u64 = 10;
/// `Retry-After` seconds on queue rejection (ADR-0004 §12).
pub const RETRY_AFTER_SECS: u64 = 5;
/// Service-wide concurrent executing reports (capacity §1).
pub const EXECUTING_SERVICE: usize = 20;
/// Service-wide concurrent heavy (`report_class=raw`) reports.
pub const HEAVY_RAW_SERVICE: usize = 4;
/// Concurrent executing reports for one user across organizations: two full
/// organizations, 30 % of the service (ADR-0004 §12, SEC-11).
pub const EXECUTING_PER_USER: usize = 6;
/// Concurrent heavy (`report_class=raw`) reports for one user: half of the
/// service-wide heavy slots, so two accounts are needed to take them all.
pub const HEAVY_RAW_PER_USER: usize = 2;

pub const REPORT_DURATION: &str = "report_request_duration_seconds";
pub const REPORT_QUEUE_WAIT: &str = "report_queue_wait_seconds";
pub const REPORT_QUEUE_REJECTED: &str = "report_queue_rejected_total";

#[derive(Debug)]
struct OrgGate {
    /// Holds a slot for the whole lifetime in the org (executing + waiting).
    admitted: Arc<Semaphore>,
    executing: Arc<Semaphore>,
}

impl OrgGate {
    fn new() -> Self {
        Self {
            admitted: Arc::new(Semaphore::new(EXECUTING_PER_ORG + QUEUED_PER_ORG)),
            executing: Arc::new(Semaphore::new(EXECUTING_PER_ORG)),
        }
    }

    /// Idle = no permits held and no external Arc clone (waiter / admit in flight).
    fn is_idle(self: &Arc<Self>) -> bool {
        let admitted_full = self.admitted.available_permits() == EXECUTING_PER_ORG + QUEUED_PER_ORG;
        let executing_full = self.executing.available_permits() == EXECUTING_PER_ORG;
        // `org_gate` returns a clone; admit holds it until permits are acquired
        // (including during the wait). strong_count == 1 → only the map entry.
        admitted_full && executing_full && Arc::strong_count(self) == 1
    }
}

/// One user's slots across all organizations.
#[derive(Debug)]
struct UserGate {
    executing: Arc<Semaphore>,
    heavy: Arc<Semaphore>,
}

impl UserGate {
    fn new() -> Self {
        Self {
            executing: Arc::new(Semaphore::new(EXECUTING_PER_USER)),
            heavy: Arc::new(Semaphore::new(HEAVY_RAW_PER_USER)),
        }
    }

    /// Same rule as [`OrgGate::is_idle`]: nothing held and no waiter in flight.
    fn is_idle(self: &Arc<Self>) -> bool {
        let executing_full = self.executing.available_permits() == EXECUTING_PER_USER;
        let heavy_full = self.heavy.available_permits() == HEAVY_RAW_PER_USER;
        executing_full && heavy_full && Arc::strong_count(self) == 1
    }
}

/// Shared report admission keyed by organization and by user.
#[derive(Debug, Clone)]
pub struct ReportQueue {
    orgs: Arc<Mutex<HashMap<Uuid, Arc<OrgGate>>>>,
    users: Arc<Mutex<HashMap<Uuid, Arc<UserGate>>>>,
    service: Arc<Semaphore>,
    heavy_raw: Arc<Semaphore>,
}

impl Default for ReportQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl ReportQueue {
    pub fn new() -> Self {
        Self {
            orgs: Arc::new(Mutex::new(HashMap::new())),
            users: Arc::new(Mutex::new(HashMap::new())),
            service: Arc::new(Semaphore::new(EXECUTING_SERVICE)),
            heavy_raw: Arc::new(Semaphore::new(HEAVY_RAW_SERVICE)),
        }
    }

    /// Evict idle org gates, then return (or create) the gate for `org`.
    ///
    /// Eviction never drops a gate that still has waiters or held permits:
    /// admit holds an `Arc` clone for the whole wait, so `strong_count > 1`.
    async fn org_gate(&self, org: Uuid) -> Arc<OrgGate> {
        let mut map = self.orgs.lock().await;
        map.retain(|id, gate| *id == org || !gate.is_idle());
        map.entry(org)
            .or_insert_with(|| Arc::new(OrgGate::new()))
            .clone()
    }

    /// Same eviction rule for users, so the map does not grow per user ever seen.
    async fn user_gate(&self, user: Uuid) -> Arc<UserGate> {
        let mut map = self.users.lock().await;
        map.retain(|id, gate| *id == user || !gate.is_idle());
        map.entry(user)
            .or_insert_with(|| Arc::new(UserGate::new()))
            .clone()
    }

    /// Admit a report that `user` runs in `org`. Holds org + user + service
    /// (+ optional heavy) permits until the returned guard drops. Org and user
    /// waits share one deadline; a portfolio or export call is one admission.
    pub async fn admit_as(
        &self,
        org: Uuid,
        user: Uuid,
        heavy_raw: bool,
    ) -> Result<ReportPermit, ReportQueueReject> {
        let gate = self.org_gate(org).await;
        let admitted = gate
            .admitted
            .clone()
            .try_acquire_owned()
            .map_err(|_| ReportQueueReject::record(RejectScope::Organization))?;
        let wait_started = Instant::now();
        let deadline = tokio::time::Instant::now() + wait_budget();
        let user_gate = self.user_gate(user).await;
        let user_executing = acquire_by(deadline, &user_gate.executing, RejectScope::User).await?;
        let user_heavy = if heavy_raw {
            Some(acquire_by(deadline, &user_gate.heavy, RejectScope::User).await?)
        } else {
            None
        };
        let executing = acquire_by(deadline, &gate.executing, RejectScope::Organization).await?;
        metrics::histogram!(REPORT_QUEUE_WAIT).record(wait_started.elapsed().as_secs_f64());

        // Service and heavy slots never wait, so nothing holds them while
        // blocked on a gate; a full service rejects like an org overflow.
        let service = self
            .service
            .clone()
            .try_acquire_owned()
            .map_err(|_| ReportQueueReject::record(RejectScope::Organization))?;
        let heavy = if heavy_raw {
            let permit = self
                .heavy_raw
                .clone()
                .try_acquire_owned()
                .map_err(|_| ReportQueueReject::record(RejectScope::Organization))?;
            Some(permit)
        } else {
            None
        };

        Ok(ReportPermit {
            _admitted: admitted,
            _user_heavy: user_heavy,
            _user_executing: user_executing,
            _executing: executing,
            _service: service,
            _heavy: heavy,
        })
    }

    /// Test hook: `admit_as` for a fresh user, so a test about the org or
    /// service limits is not bounded by the user cap.
    #[cfg(test)]
    pub async fn admit(
        &self,
        org: Uuid,
        heavy_raw: bool,
    ) -> Result<ReportPermit, ReportQueueReject> {
        self.admit_as(org, Uuid::new_v4(), heavy_raw).await
    }

    /// Test hook: reserve org `admitted` slots without taking `executing`, so
    /// the wait line can be filled deterministically.
    #[cfg(test)]
    pub async fn reserve_admitted_for_test(
        &self,
        org: Uuid,
        n: usize,
    ) -> Vec<OwnedSemaphorePermit> {
        let gate = self.org_gate(org).await;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(
                gate.admitted
                    .clone()
                    .try_acquire_owned()
                    .expect("admitted slot"),
            );
        }
        out
    }

    /// Test hook: take `n` executing slots of `user` without a report.
    #[cfg(test)]
    pub async fn reserve_user_executing_for_test(
        &self,
        user: Uuid,
        n: usize,
    ) -> Vec<OwnedSemaphorePermit> {
        let gate = self.user_gate(user).await;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(
                gate.executing
                    .clone()
                    .try_acquire_owned()
                    .expect("user executing slot"),
            );
        }
        out
    }

    /// Test hook: how many org gates the map currently retains.
    #[cfg(test)]
    pub async fn org_gate_count_for_test(&self) -> usize {
        self.orgs.lock().await.len()
    }

    /// Test hook: how many user gates the map currently retains.
    #[cfg(test)]
    pub async fn user_gate_count_for_test(&self) -> usize {
        self.users.lock().await.len()
    }

    /// Test hook: available heavy-raw permits (for SLO class → cap capture).
    #[cfg(test)]
    pub fn heavy_raw_available_for_test(&self) -> usize {
        self.heavy_raw.available_permits()
    }

    /// Test hook: available service-wide executing permits.
    #[cfg(test)]
    pub fn service_available_for_test(&self) -> usize {
        self.service.available_permits()
    }
}

/// Wait for `semaphore` until `deadline`; the timeout is a rejection by `scope`.
async fn acquire_by(
    deadline: tokio::time::Instant,
    semaphore: &Arc<Semaphore>,
    scope: RejectScope,
) -> Result<OwnedSemaphorePermit, ReportQueueReject> {
    match tokio::time::timeout_at(deadline, semaphore.clone().acquire_owned()).await {
        Ok(Ok(permit)) => Ok(permit),
        Ok(Err(_)) | Err(_) => Err(ReportQueueReject::record(scope)),
    }
}

fn wait_budget() -> Duration {
    // Keep production at 10 s; unit tests use a short budget so timeout is
    // observable without tokio `test-util`.
    if cfg!(test) {
        Duration::from_millis(80)
    } else {
        Duration::from_secs(WAIT_SECS)
    }
}

/// Held for the duration of report execution.
#[derive(Debug)]
pub struct ReportPermit {
    // Fields drop in declaration order: the user heavy permit goes before the
    // user executing one, so a heavy permit is never held without it.
    _admitted: OwnedSemaphorePermit,
    _user_heavy: Option<OwnedSemaphorePermit>,
    _user_executing: OwnedSemaphorePermit,
    _executing: OwnedSemaphorePermit,
    _service: OwnedSemaphorePermit,
    _heavy: Option<OwnedSemaphorePermit>,
}

/// Which limit refused a report (the `scope` of the 429).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectScope {
    Organization,
    User,
}

impl RejectScope {
    const fn label(self) -> &'static str {
        match self {
            Self::Organization => "organization",
            Self::User => "user",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReportQueueReject {
    pub scope: RejectScope,
}

impl ReportQueueReject {
    fn record(scope: RejectScope) -> Self {
        metrics::counter!(REPORT_QUEUE_REJECTED).increment(1);
        Self { scope }
    }

    pub const fn retry_after_secs(self) -> u64 {
        RETRY_AFTER_SECS
    }

    /// The 429 every report route answers with, whichever gate refused.
    pub fn into_api_error(self) -> ApiError {
        ApiError {
            retry: Some(self.retry_after_secs()),
            scope: Some(self.scope.label()),
            ..ApiError::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn overflow_of_admitted_line_rejects_immediately() {
        let q = ReportQueue::new();
        let org = Uuid::new_v4();
        // Occupy every admitted slot (3 executing would also work; fill via hook).
        let _reserved = q
            .reserve_admitted_for_test(org, EXECUTING_PER_ORG + QUEUED_PER_ORG)
            .await;
        let err = q
            .admit(org, false)
            .await
            .expect_err("17th queued / overflow");
        assert_eq!(err.retry_after_secs(), RETRY_AFTER_SECS);
    }

    #[tokio::test]
    async fn wait_timeout_rejects_with_retry_after_five() {
        let q = ReportQueue::new();
        let org = Uuid::new_v4();
        let mut holders = Vec::new();
        for _ in 0..EXECUTING_PER_ORG {
            holders.push(q.admit(org, false).await.expect("executing"));
        }
        let err = q
            .admit(org, false)
            .await
            .expect_err("wait budget elapsed → reject");
        assert_eq!(err.retry_after_secs(), 5);
        drop(holders);
    }

    #[tokio::test]
    async fn other_org_is_isolated() {
        let q = ReportQueue::new();
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let _reserved = q
            .reserve_admitted_for_test(a, EXECUTING_PER_ORG + QUEUED_PER_ORG)
            .await;
        assert!(
            q.admit(b, false).await.is_ok(),
            "org B must not share A's queue"
        );
    }

    #[tokio::test]
    async fn heavy_raw_cap_rejects_fifth() {
        let q = ReportQueue::new();
        assert_eq!(q.heavy_raw_available_for_test(), HEAVY_RAW_SERVICE);
        // Spread across orgs so org executing (3) is not the limiting factor.
        let mut heavy = Vec::new();
        for _ in 0..HEAVY_RAW_SERVICE {
            let org = Uuid::new_v4();
            heavy.push(q.admit(org, true).await.expect("heavy"));
        }
        assert_eq!(q.heavy_raw_available_for_test(), 0);
        let err = q
            .admit(Uuid::new_v4(), true)
            .await
            .expect_err("5th heavy raw");
        assert_eq!(err.retry_after_secs(), 5);
        assert!(q.admit(Uuid::new_v4(), false).await.is_ok());
    }

    #[tokio::test]
    async fn idle_org_gate_is_evicted_without_leaking_slots() {
        let q = ReportQueue::new();
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        {
            let _p = q.admit(a, false).await.expect("a");
            assert_eq!(q.org_gate_count_for_test().await, 1);
        }
        // After drop, next org_gate for B must evict A's idle entry.
        let _p = q.admit(b, false).await.expect("b");
        assert_eq!(
            q.org_gate_count_for_test().await,
            1,
            "idle org A must not be retained after eviction pass"
        );
        // Re-admit A creates a fresh gate; no slot leak from the old one.
        drop(_p);
        let _a2 = q.admit(a, false).await.expect("a again");
        assert!(q.admit(a, false).await.is_ok());
    }

    #[tokio::test]
    async fn eviction_does_not_drop_gate_while_waiter_holds_arc() {
        let q = ReportQueue::new();
        let a = Uuid::new_v4();
        let mut holders = Vec::new();
        for _ in 0..EXECUTING_PER_ORG {
            holders.push(q.admit(a, false).await.expect("exec"));
        }
        // Waiter holds Arc during wait_budget; eviction from another org must keep A.
        let q2 = q.clone();
        let waiter = tokio::spawn(async move { q2.admit(a, false).await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        let _b = q.admit(Uuid::new_v4(), false).await.expect("b");
        assert!(
            q.org_gate_count_for_test().await >= 2,
            "gate A must survive while waiter is in flight"
        );
        drop(holders);
        let _ = waiter.await;
    }
}

#[cfg(test)]
#[path = "queue_user_tests.rs"]
mod user_tests;

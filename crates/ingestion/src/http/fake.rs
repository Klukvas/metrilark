//! Deterministic control plane for tests; never linked into production by default.
use super::control::{
    ControlPlane, Credential, DiagnosticLookup, DiagnosticOutcome, DiagnosticReserve, Lookup,
    Resolved,
};
use chrono::{DateTime, Utc};
use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering},
};
use uuid::Uuid;

pub struct FakeControlPlane {
    state: Mutex<(DateTime<Utc>, Lookup)>,
    lookups: AtomicUsize,
    diagnostic: Mutex<DiagnosticLookup>,
    diagnostic_lookups: AtomicUsize,
    diagnostic_reserve: Mutex<DiagnosticReserve>,
    diagnostic_reserves: AtomicUsize,
    diagnostic_outcomes: Mutex<Vec<(Uuid, Uuid, DiagnosticOutcome)>>,
    refreshes: AtomicUsize,
    refresh_result: Mutex<Option<Lookup>>,
    key_uses: Mutex<Vec<(Uuid, bool)>>,
    snapshot: Mutex<crate::admission::Snapshot>,
}
impl std::fmt::Debug for FakeControlPlane {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FakeControlPlane([redacted])")
    }
}
impl FakeControlPlane {
    pub fn new(now: DateTime<Utc>, lookup: Lookup) -> Self {
        Self {
            state: Mutex::new((now, lookup)),
            lookups: AtomicUsize::new(0),
            diagnostic: Mutex::new(DiagnosticLookup::NotImplemented),
            diagnostic_lookups: AtomicUsize::new(0),
            diagnostic_reserve: Mutex::new(DiagnosticReserve::Ok),
            diagnostic_reserves: AtomicUsize::new(0),
            diagnostic_outcomes: Mutex::new(Vec::new()),
            refreshes: AtomicUsize::new(0),
            refresh_result: Mutex::new(None),
            key_uses: Mutex::new(Vec::new()),
            snapshot: Mutex::new(Ok(None)),
        }
    }
    pub fn set_diagnostic_lookup(&self, result: DiagnosticLookup) {
        *self.diagnostic.lock().expect("diagnostic") = result;
    }
    pub fn diagnostic_lookups(&self) -> usize {
        self.diagnostic_lookups.load(Ordering::SeqCst)
    }
    pub fn set_diagnostic_reserve(&self, result: DiagnosticReserve) {
        *self.diagnostic_reserve.lock().expect("diagnostic reserve") = result;
    }
    pub fn diagnostic_reserves(&self) -> usize {
        self.diagnostic_reserves.load(Ordering::SeqCst)
    }
    pub fn diagnostic_outcomes(&self) -> Vec<(Uuid, Uuid, DiagnosticOutcome)> {
        self.diagnostic_outcomes
            .lock()
            .expect("diagnostic outcomes")
            .clone()
    }
    pub fn set_admission_snapshot(&self, snapshot: crate::admission::Snapshot) {
        *self.snapshot.lock().expect("fake snapshot") = snapshot;
    }
    pub fn set_lookup(&self, lookup: Lookup) {
        self.state.lock().expect("fake state").1 = lookup;
    }
    pub fn set_now(&self, now: DateTime<Utc>) {
        self.state.lock().expect("fake state").0 = now;
    }
    pub fn lookups(&self) -> usize {
        self.lookups.load(Ordering::SeqCst)
    }
    /// Separate primary result allows tests to retain an old positive cache.
    pub fn set_refresh(&self, lookup: Lookup) {
        *self.refresh_result.lock().expect("fake refresh") = Some(lookup);
    }
    pub fn refreshes(&self) -> usize {
        self.refreshes.load(Ordering::SeqCst)
    }
    /// Every `key_used` call: the key row and the browser signal.
    pub fn key_uses(&self) -> Vec<(Uuid, bool)> {
        self.key_uses.lock().expect("fake key uses").clone()
    }
}
impl ControlPlane for FakeControlPlane {
    async fn diagnostic_token_lookup(
        &self,
        _digest: [u8; 32],
        _tenant: &crate::journal::AuthorizedTenant,
    ) -> DiagnosticLookup {
        self.diagnostic_lookups.fetch_add(1, Ordering::SeqCst);
        *self.diagnostic.lock().expect("diagnostic")
    }
    async fn diagnostic_token_reserve(
        &self,
        _token_id: Uuid,
        _tenant: &crate::journal::AuthorizedTenant,
        _event_tag: [u8; 8],
    ) -> DiagnosticReserve {
        self.diagnostic_reserves.fetch_add(1, Ordering::SeqCst);
        *self.diagnostic_reserve.lock().expect("diagnostic reserve")
    }
    fn diagnostic_token_outcome(
        &self,
        token_id: Uuid,
        project_id: Uuid,
        outcome: DiagnosticOutcome,
    ) {
        self.diagnostic_outcomes
            .lock()
            .expect("diagnostic outcomes")
            .push((token_id, project_id, outcome));
    }
    fn admission_snapshot(&self) -> crate::admission::Snapshot {
        self.snapshot.lock().expect("fake snapshot").clone()
    }
    async fn lookup(&self, _credential: &Credential) -> Lookup {
        self.lookups.fetch_add(1, Ordering::SeqCst);
        self.state.lock().expect("fake state").1.clone()
    }
    async fn refresh(&self, credential: &Credential) -> Lookup {
        self.refreshes.fetch_add(1, Ordering::SeqCst);
        let result = self.refresh_result.lock().expect("fake refresh").clone();
        match result {
            Some(result) => {
                self.lookups.fetch_add(1, Ordering::SeqCst);
                result
            }
            None => self.lookup(credential).await,
        }
    }
    fn now(&self) -> DateTime<Utc> {
        self.state.lock().expect("fake state").0
    }
    fn key_used(&self, resolved: &Resolved, from_browser: bool) {
        self.key_uses
            .lock()
            .expect("fake key uses")
            .push((resolved.key_id, from_browser));
    }
}

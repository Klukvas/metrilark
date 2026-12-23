use super::*;
use std::{
    collections::HashSet,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, AtomicUsize},
    },
};
use tokio::sync::{Notify, Semaphore};

struct FakeSalts {
    verification: StdMutex<Result<(), SaltStorageError>>,
    checks: AtomicUsize,
    reads: AtomicUsize,
    inserts: AtomicUsize,
    rows: StdMutex<HashSet<NaiveDate>>,
    existing: bool,
    paused: AtomicBool,
    entered: Notify,
    release: Semaphore,
}

impl FakeSalts {
    fn new(result: Result<(), SaltStorageError>, existing: bool) -> Self {
        Self {
            verification: StdMutex::new(result),
            checks: AtomicUsize::new(0),
            reads: AtomicUsize::new(0),
            inserts: AtomicUsize::new(0),
            rows: StdMutex::new(HashSet::new()),
            existing,
            paused: AtomicBool::new(false),
            entered: Notify::new(),
            release: Semaphore::new(0),
        }
    }
}

impl SaltSource for FakeSalts {
    async fn verify(&self) -> Result<(), SaltStorageError> {
        self.checks.fetch_add(1, Ordering::SeqCst);
        self.entered.notify_one();
        if self.paused.load(Ordering::SeqCst) {
            let _permit = self.release.acquire().await.expect("release");
        }
        *self.verification.lock().expect("verification")
    }
    async fn fetch(&self, _: &str, date: NaiveDate) -> Result<Option<Vec<u8>>, LoadError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Ok((self.existing || self.rows.lock().expect("rows").contains(&date)).then(|| vec![7; 32]))
    }
    async fn insert(&self, _: &str, date: NaiveDate) -> Result<(), LoadError> {
        self.inserts.fetch_add(1, Ordering::SeqCst);
        self.rows.lock().expect("rows").insert(date);
        Ok(())
    }
}

fn zone() -> TimezoneState {
    TimezoneState {
        timezone: chrono_tz::UTC,
        floor_date: None,
        floor_day_start: None,
        effective_at: None,
        pending: None,
    }
}

fn now() -> DateTime<Utc> {
    "2026-11-27T12:00:00Z".parse().expect("date")
}

#[tokio::test]
async fn unavailable_retries_without_any_salt_reads_or_insert_attempts() {
    let state = SaltStorage::default();
    let source = FakeSalts::new(Err(SaltStorageError::Unavailable), false);
    assert!(load_salts(&state, &source, &zone(), now()).await.is_err());
    assert_eq!(source.reads.load(Ordering::SeqCst), 0);
    assert_eq!(source.inserts.load(Ordering::SeqCst), 0);
    *source.verification.lock().expect("verification") = Ok(());
    assert!(
        !load_salts(&state, &source, &zone(), now())
            .await
            .expect("recovered")
            .is_empty()
    );
    let inserted = source.inserts.load(Ordering::SeqCst);
    assert!(inserted > 0);
    // A later catalog outage must not revoke the successful check or prevent
    // missing dates from being inserted on that already verified pool.
    *source.verification.lock().expect("verification") = Err(SaltStorageError::Unavailable);
    load_salts(&state, &source, &zone(), now() + chrono::Duration::days(3))
        .await
        .expect("later salts");
    assert!(source.inserts.load(Ordering::SeqCst) > inserted);
    assert_eq!(source.checks.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn logged_and_missing_refuse_existing_rows_and_stay_sticky() {
    for refusal in [SaltStorageError::NotUnlogged, SaltStorageError::Missing] {
        for existing in [false, true] {
            let state = SaltStorage::default();
            let source = FakeSalts::new(Err(refusal), existing);
            assert!(load_salts(&state, &source, &zone(), now()).await.is_err());
            *source.verification.lock().expect("verification") = Ok(());
            state.confirm();
            assert!(load_salts(&state, &source, &zone(), now()).await.is_err());
            assert_eq!(state.refusal(), Some(refusal));
            assert_eq!(source.checks.load(Ordering::SeqCst), 1);
            assert_eq!(source.reads.load(Ordering::SeqCst), 0);
            assert_eq!(source.inserts.load(Ordering::SeqCst), 0);
        }
    }
}

#[tokio::test]
async fn concurrent_loads_share_one_verification_before_inserting() {
    let state = Arc::new(SaltStorage::default());
    let source = Arc::new(FakeSalts::new(Ok(()), false));
    source.paused.store(true, Ordering::SeqCst);
    let mut tasks = Vec::new();
    for _ in 0..16 {
        let (state, source) = (state.clone(), source.clone());
        tasks.push(tokio::spawn(async move {
            load_salts(&state, source.as_ref(), &zone(), now()).await
        }));
    }
    source.entered.notified().await;
    assert_eq!(source.inserts.load(Ordering::SeqCst), 0);
    source.release.add_permits(1);
    for task in tasks {
        task.await.expect("task").expect("salts");
    }
    assert_eq!(source.checks.load(Ordering::SeqCst), 1);
    assert!(source.inserts.load(Ordering::SeqCst) > 0);
}

#[tokio::test]
async fn cancelled_verification_can_be_retried_before_inserting() {
    let state = SaltStorage::default();
    let source = FakeSalts::new(Ok(()), false);
    source.paused.store(true, Ordering::SeqCst);
    let zone = zone();
    let mut load = Box::pin(load_salts(&state, &source, &zone, now()));
    tokio::select! {
        _ = source.entered.notified() => {},
        _ = &mut load => panic!("check should remain paused"),
    }
    drop(load);
    assert_eq!(source.inserts.load(Ordering::SeqCst), 0);
    source.paused.store(false, Ordering::SeqCst);
    load_salts(&state, &source, &zone, now())
        .await
        .expect("retry");
    assert_eq!(source.checks.load(Ordering::SeqCst), 2);
    assert!(source.inserts.load(Ordering::SeqCst) > 0);
}

#[tokio::test]
async fn concurrent_startup_confirmation_never_clears_a_discovered_refusal() {
    let state = SaltStorage::default();
    let source = FakeSalts::new(Err(SaltStorageError::NotUnlogged), true);
    source.paused.store(true, Ordering::SeqCst);
    let check = state.ensure(|| source.verify());
    tokio::pin!(check);
    tokio::select! { _ = source.entered.notified() => {}, _ = &mut check => panic!("paused") }
    state.confirm();
    source.release.add_permits(1);
    assert_eq!(check.await, Err(SaltStorageError::NotUnlogged));
    state.confirm();
    assert_eq!(state.refusal(), Some(SaltStorageError::NotUnlogged));
}

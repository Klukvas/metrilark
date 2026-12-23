use super::*;
use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use tracing::instrument::WithSubscriber;

type Outcome<E> = Option<Result<(), E>>;

struct FakeEpoch {
    outcomes: Mutex<VecDeque<Outcome<EpochError>>>,
    reads: AtomicUsize,
    refused: AtomicBool,
}

impl FakeEpoch {
    fn guard(
        expected: ExpectedEpoch,
        outcomes: Vec<Outcome<EpochError>>,
    ) -> (EpochGuard, Arc<Self>) {
        let source = Arc::new(Self {
            outcomes: Mutex::new(outcomes.into()),
            reads: AtomicUsize::new(0),
            refused: AtomicBool::new(false),
        });
        let guard = EpochGuard {
            source: source.clone(),
            status: Arc::new(AtomicU8::new(UNCONFIRMED)),
            expected,
        };
        (guard, source)
    }
}

impl EpochSource for FakeEpoch {
    fn refusal(&self) -> bool {
        self.refused.load(Ordering::SeqCst)
    }

    fn verify(&self) -> CheckFuture<'_, EpochError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let result = self
            .outcomes
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected epoch read");
        Box::pin(async move {
            match result {
                Some(result) => result,
                None => std::future::pending().await,
            }
        })
    }
}

struct FakeSalt {
    outcomes: Mutex<VecDeque<Outcome<SaltStorageError>>>,
    reads: AtomicUsize,
    status: AtomicU8,
}

impl FakeSalt {
    fn guard(outcomes: Vec<Outcome<SaltStorageError>>) -> (SaltGuard, Arc<Self>) {
        let source = Arc::new(Self {
            outcomes: Mutex::new(outcomes.into()),
            reads: AtomicUsize::new(0),
            status: AtomicU8::new(UNCONFIRMED),
        });
        (
            SaltGuard {
                source: source.clone(),
            },
            source,
        )
    }
}

impl SaltSource for FakeSalt {
    fn confirmed(&self) -> bool {
        self.status.load(Ordering::SeqCst) == VERIFIED
    }
    fn refusal(&self) -> Option<SaltStorageError> {
        match self.status.load(Ordering::SeqCst) {
            2 => Some(SaltStorageError::Missing),
            3 => Some(SaltStorageError::NotUnlogged),
            _ => None,
        }
    }
    fn verify(&self) -> CheckFuture<'_, SaltStorageError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let result = self
            .outcomes
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected salt read");
        Box::pin(async move {
            let result = match result {
                Some(result) => result,
                None => std::future::pending().await,
            };
            match result {
                Ok(()) => {
                    self.status.store(VERIFIED, Ordering::SeqCst);
                }
                Err(SaltStorageError::Missing) => {
                    self.status.store(2, Ordering::SeqCst);
                }
                Err(SaltStorageError::NotUnlogged) => {
                    self.status.store(3, Ordering::SeqCst);
                }
                Err(SaltStorageError::Unavailable) => {}
            }
            result
        })
    }
}

async fn settle() {
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
}

async fn advance(duration: Duration) {
    tokio::time::advance(duration).await;
    settle().await;
}

fn shutdown() -> (tokio::sync::oneshot::Sender<()>, Shutdown) {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    (
        sender,
        Shutdown::on(async {
            let _ = receiver.await;
        }),
    )
}

fn mismatch() -> EpochError {
    EpochError::Mismatch {
        expected: 1,
        actual: 2,
    }
}

#[tokio::test(start_paused = true)]
async fn prebind_success_is_shared_with_both_probes() {
    let (epoch, _) = FakeEpoch::guard(ExpectedEpoch::Required(1), vec![Some(Ok(()))]);
    let (salt, _) = FakeSalt::guard(vec![Some(Ok(()))]);
    assert!(epoch.check().await.is_err());
    assert!(salt.check().await.is_err());
    assert_eq!(check(epoch.clone(), salt.clone()).await, Ok(()));
    assert!(epoch.check().await.is_ok());
    assert!(salt.check().await.is_ok());
}

#[tokio::test(start_paused = true)]
async fn startup_timeout_never_confirms_either_invariant() {
    let (epoch, _) = FakeEpoch::guard(ExpectedEpoch::Required(1), vec![None]);
    let (salt, _) = FakeSalt::guard(vec![None]);
    let start = Instant::now();
    assert_eq!(check(epoch.clone(), salt.clone()).await, Ok(()));
    assert_eq!(start.elapsed(), CHECK_TIMEOUT);
    assert!(epoch.check().await.is_err());
    assert!(salt.check().await.is_err());
}

#[tokio::test(start_paused = true)]
async fn each_prebind_check_is_bounded_and_an_outage_does_not_hide_refusals() {
    for (salt, code) in [
        (SaltStorageError::NotUnlogged, "ingest_salt_not_unlogged"),
        (SaltStorageError::Missing, "ingest_salt_missing"),
    ] {
        assert_eq!(
            bounded_checks(std::future::pending(), async { Err(salt) }).await,
            Err(code)
        );
    }
    for (epoch, code) in [
        (mismatch(), "journal_epoch_mismatch"),
        (EpochError::NoActiveMeta, "journal_no_active_meta"),
    ] {
        assert_eq!(
            bounded_checks(async { Err(epoch) }, std::future::pending()).await,
            Err(code)
        );
    }
    assert_eq!(
        bounded_checks(async { Err(EpochError::Unavailable) }, async {
            Err(SaltStorageError::Unavailable)
        })
        .await,
        Ok(())
    );
}

#[tokio::test(start_paused = true)]
async fn salt_retries_outages_recovers_and_keeps_job_alive_without_more_reads() {
    let (salt, source) = FakeSalt::guard(vec![
        Some(Err(SaltStorageError::Unavailable)),
        None,
        Some(Ok(())),
    ]);
    let (stop, shutdown) = shutdown();
    let running = tokio::spawn(watch_salt(salt.clone(), shutdown));
    settle().await;
    assert!(salt.check().await.is_err());
    advance(POLL_INTERVAL).await;
    assert_eq!(source.reads.load(Ordering::SeqCst), 2);
    advance(CHECK_TIMEOUT).await;
    assert!(salt.check().await.is_err());
    advance(POLL_INTERVAL).await;
    assert!(salt.check().await.is_ok());
    for _ in 0..3 {
        advance(EPOCH_INTERVAL).await;
    }
    assert_eq!(source.reads.load(Ordering::SeqCst), 3);
    assert!(!running.is_finished());
    stop.send(()).unwrap();
    assert_eq!(running.await.unwrap(), Ok(()));
}

#[tokio::test(start_paused = true)]
async fn required_epoch_keeps_verifying_and_recovers_after_missing_meta() {
    let (epoch, source) = FakeEpoch::guard(
        ExpectedEpoch::Required(1),
        vec![
            Some(Ok(())),
            Some(Err(EpochError::NoActiveMeta)),
            Some(Err(EpochError::Unavailable)),
            Some(Ok(())),
            Some(Err(mismatch())),
        ],
    );
    assert_eq!(epoch.verify().await, Ok(()));
    let (_stop, shutdown) = shutdown();
    let running = tokio::spawn(watch_epoch(epoch.clone(), shutdown));
    settle().await;
    assert_eq!(source.reads.load(Ordering::SeqCst), 1);
    advance(EPOCH_INTERVAL).await;
    assert!(epoch.check().await.is_err());
    assert!(!running.is_finished());
    advance(EPOCH_INTERVAL).await;
    assert!(epoch.check().await.is_err());
    advance(EPOCH_INTERVAL).await;
    assert!(epoch.check().await.is_ok());
    advance(EPOCH_INTERVAL).await;
    assert!(epoch.check().await.is_err());
    assert_eq!(running.await.unwrap(), Err(()));
    assert_eq!(source.reads.load(Ordering::SeqCst), 5);
}

#[tokio::test(start_paused = true)]
async fn development_retries_until_success_then_only_supervises_writer_refusal() {
    let (epoch, source) = FakeEpoch::guard(
        ExpectedEpoch::DevelopmentUnchecked,
        vec![
            Some(Err(EpochError::Unavailable)),
            Some(Err(EpochError::NoActiveMeta)),
            Some(Ok(())),
        ],
    );
    let (_stop, shutdown) = shutdown();
    let running = tokio::spawn(watch_epoch(epoch.clone(), shutdown));
    settle().await;
    assert!(epoch.check().await.is_err());
    advance(EPOCH_INTERVAL).await;
    assert!(epoch.check().await.is_err());
    advance(EPOCH_INTERVAL).await;
    assert!(epoch.check().await.is_ok());
    for _ in 0..3 {
        advance(EPOCH_INTERVAL).await;
    }
    assert_eq!(source.reads.load(Ordering::SeqCst), 3);
    assert!(!running.is_finished());
    source.refused.store(true, Ordering::SeqCst);
    assert!(epoch.check().await.is_err());
    advance(POLL_INTERVAL).await;
    assert_eq!(running.await.unwrap(), Err(()));
}

#[tokio::test(start_paused = true)]
async fn unavailable_preserves_verified_epoch_and_mismatch_is_sticky() {
    let (epoch, _) = FakeEpoch::guard(
        ExpectedEpoch::Required(1),
        vec![
            Some(Ok(())),
            Some(Err(EpochError::Unavailable)),
            Some(Err(mismatch())),
            Some(Ok(())),
        ],
    );
    assert!(epoch.verify().await.is_ok());
    assert!(epoch.verify().await.is_err());
    assert!(epoch.check().await.is_ok());
    assert!(epoch.verify().await.is_err());
    assert!(epoch.verify().await.is_ok());
    assert!(epoch.check().await.is_err());
}

#[tokio::test(start_paused = true)]
async fn writer_refusal_and_shutdown_remain_responsive_during_epoch_read() {
    let (epoch, source) = FakeEpoch::guard(ExpectedEpoch::Required(1), vec![None]);
    let (_stop, shutdown) = shutdown();
    let running = tokio::spawn(watch_epoch(epoch.clone(), shutdown));
    settle().await;
    assert_eq!(source.reads.load(Ordering::SeqCst), 1);
    source.refused.store(true, Ordering::SeqCst);
    advance(POLL_INTERVAL).await;
    assert!(epoch.check().await.is_err());
    assert_eq!(running.await.unwrap(), Err(()));

    let (epoch, _) = FakeEpoch::guard(ExpectedEpoch::Required(1), vec![None]);
    let (stop, shutdown) = self::shutdown();
    let running = tokio::spawn(watch_epoch(epoch, shutdown));
    settle().await;
    let start = Instant::now();
    stop.send(()).unwrap();
    assert_eq!(running.await.unwrap(), Ok(()));
    assert_eq!(start.elapsed(), Duration::ZERO);
}

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test(start_paused = true)]
async fn salt_monitor_logs_structured_fatal_errors_for_reads_and_request_refusals() {
    for (error, code, status) in [
        (SaltStorageError::Missing, "ingest_salt_missing", 2),
        (SaltStorageError::NotUnlogged, "ingest_salt_not_unlogged", 3),
    ] {
        for from_request in [false, true] {
            let (salt, source) =
                FakeSalt::guard(vec![if from_request { None } else { Some(Err(error)) }]);
            let logs = Captured::default();
            let sink = logs.clone();
            let subscriber = tracing_subscriber::fmt()
                .json()
                .without_time()
                .with_writer(move || sink.clone())
                .finish();
            let (_stop, shutdown) = shutdown();
            let running =
                tokio::spawn(watch_salt(salt.clone(), shutdown).with_subscriber(subscriber));
            settle().await;
            if from_request {
                source.status.store(status, Ordering::SeqCst);
                advance(POLL_INTERVAL).await;
            }
            assert!(salt.check().await.is_err());
            assert_eq!(running.await.unwrap(), Err(()));
            let text = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
            let record: serde_json::Value = serde_json::from_str(text.trim()).unwrap();
            assert_eq!(record["level"], "ERROR");
            assert_eq!(record["fields"]["code"], code);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn salt_shutdown_drops_an_inflight_read_without_waiting_for_timeout() {
    let (salt, source) = FakeSalt::guard(vec![None]);
    let (stop, shutdown) = shutdown();
    let running = tokio::spawn(watch_salt(salt, shutdown));
    settle().await;
    assert_eq!(source.reads.load(Ordering::SeqCst), 1);
    let start = Instant::now();
    stop.send(()).unwrap();
    assert_eq!(running.await.unwrap(), Ok(()));
    assert_eq!(start.elapsed(), Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn epoch_monitor_logs_a_structured_mismatch_before_failing() {
    let (epoch, _) = FakeEpoch::guard(ExpectedEpoch::Required(1), vec![Some(Err(mismatch()))]);
    let logs = Captured::default();
    let sink = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .without_time()
        .with_writer(move || sink.clone())
        .finish();
    let (_stop, shutdown) = shutdown();
    assert_eq!(
        watch_epoch(epoch.clone(), shutdown)
            .with_subscriber(subscriber)
            .await,
        Err(())
    );
    assert!(epoch.check().await.is_err());
    let text = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    let record: serde_json::Value = serde_json::from_str(text.trim()).unwrap();
    assert_eq!(record["level"], "ERROR");
    assert_eq!(record["fields"]["code"], "journal_epoch_mismatch");
}

//! The final CP snapshot: retried before any slot, used exactly once.
use super::*;
use crate::budget_sampler::seed::control::{CP_MAX_ATTEMPTS, classify};
use crate::budget_sampler::seed::fetch::fetch_ledger;

fn ledger_rows() -> Vec<LedgerRow> {
    [1, 2]
        .into_iter()
        .map(|count| LedgerRow {
            environment_id: Uuid::from_u128(80),
            window_start: at(0),
            quota: QuotaRow {
                count,
                ..row(count)
            },
        })
        .collect()
}

fn receipt(rows: &[LedgerRow]) -> FinalLedgerReceipt {
    FinalLedgerReceipt {
        receipt_id: Uuid::from_u128(60),
        operation_id: Uuid::from_u128(20),
        target: origin(2),
        cursor: cursor(None),
        counts_sha256: ledger_digest(rows).expect("digest"),
    }
}

#[tokio::test(start_paused = true)]
async fn cp_failures_before_the_slot_are_retried_every_ten_seconds_and_used_once() {
    let rows = ledger_rows();
    let mut cp = CountingControlPlane::new(cursor(None), rows.clone());
    cp.unavailable_attempts = 1;
    // Second attempt fails at start, third in the middle of the read.
    cp.failures = VecDeque::from([0, 1]);
    let (attempts, starts, fetches) = (cp.attempts.clone(), cp.starts.clone(), cp.fetches.clone());
    let releases = cp.releases.clone();
    let started = tokio::time::Instant::now();
    let mut events = Vec::new();
    let image = fetch_ledger(&mut cp, &receipt(&rows), &mut |event| events.push(event))
        .await
        .expect("fourth attempt succeeds");
    assert_eq!(Vec::from(image.rows), rows);
    let times = attempts.lock().expect("attempt times").clone();
    assert_eq!(times.len(), 4);
    for pair in times.windows(2) {
        assert_eq!(pair[1] - pair[0], CP_RETRY_INTERVAL);
    }
    assert_eq!(tokio::time::Instant::now() - started, CP_RETRY_INTERVAL * 3);
    assert_eq!(starts.load(Ordering::SeqCst), 3);
    assert_eq!(fetches.load(Ordering::SeqCst), 1, "one complete snapshot");
    assert_eq!(
        releases.load(Ordering::SeqCst),
        4,
        "every attempt ends its session"
    );
    assert!(events.is_empty(), "thirty seconds is no page");
}

#[tokio::test(start_paused = true)]
async fn a_cp_wait_beyond_five_minutes_pages_once() {
    let rows = ledger_rows();
    let mut cp = CountingControlPlane::new(cursor(None), rows.clone());
    cp.unavailable_attempts = 40;
    let mut events = Vec::new();
    fetch_ledger(&mut cp, &receipt(&rows), &mut |event| events.push(event))
        .await
        .expect("eventual contact");
    assert_eq!(events, vec![SeedEvent::CpWaitingTooLong]);
    assert_eq!(SeedEvent::CpWaitingTooLong.level(), "error");
}

#[tokio::test(start_paused = true)]
async fn a_wrong_snapshot_closes_without_retry() {
    let rows = ledger_rows();
    let mut cp = CountingControlPlane::new(cursor(None), rows.clone());
    let starts = cp.starts.clone();
    let releases = cp.releases.clone();
    let mut stale = receipt(&rows);
    stale.counts_sha256 = [7; 32];
    let result = fetch_ledger(&mut cp, &stale, &mut |_| {}).await;
    assert_eq!(result.map(|image| image.rows), Err(Closed::FinalReceipt));
    assert_eq!(starts.load(Ordering::SeqCst), 1);
    assert_eq!(
        releases.load(Ordering::SeqCst),
        1,
        "a refused snapshot ends its session at once"
    );
    // Manual negative CP net is preserved, including during a cursor read.
    let mut negative = rows.clone();
    negative[1].quota.count = -1;
    let mut cp = CountingControlPlane::new(cursor(None), negative.clone());
    let image = fetch_ledger(&mut cp, &receipt(&negative), &mut |_| {})
        .await
        .expect("signed CP net");
    assert_eq!(Vec::from(image.rows), negative);
}

#[tokio::test(start_paused = true)]
async fn an_unavailable_cp_closes_after_ten_minutes_of_attempts() {
    let rows = ledger_rows();
    let mut cp = CountingControlPlane::new(cursor(None), rows.clone());
    cp.unavailable_attempts = 1_000;
    let attempts = cp.attempts.clone();
    let started = tokio::time::Instant::now();
    let mut events = Vec::new();
    let result = fetch_ledger(&mut cp, &receipt(&rows), &mut |event| events.push(event)).await;
    assert_eq!(
        result.map(|image| image.rows),
        Err(Closed::CpRetriesExhausted)
    );
    let count = attempts.lock().expect("attempt times").len();
    assert_eq!(count, usize::try_from(CP_MAX_ATTEMPTS).expect("attempts"));
    assert_eq!(
        tokio::time::Instant::now() - started,
        CP_RETRY_INTERVAL * (CP_MAX_ATTEMPTS - 1),
        "no sleep after the last attempt"
    );
    assert_eq!(
        events,
        vec![SeedEvent::CpWaitingTooLong],
        "paged before closing"
    );
}

#[test]
fn only_transient_cp_failures_are_retried() {
    for transient in [None, Some("08006"), Some("57P01"), Some("53300")] {
        assert_eq!(classify(transient), Closed::CpUnavailable, "{transient:?}");
    }
    assert_eq!(classify(Some("57014")), Closed::CpStatementAborted);
    for fatal in [Some("53200"), Some("55000"), Some("42501"), Some("22023")] {
        assert_eq!(classify(fatal), Closed::Database, "{fatal:?}");
    }
}

/// A connected peer may stop responding at any client boundary; server-side
/// statement_timeout cannot bound those awaits.
struct HungControlPlane {
    stage: u8,
    releases: usize,
}
impl SeedControlPlane for HungControlPlane {
    async fn ready(&mut self) -> Result<(), Closed> {
        if self.stage == 0 {
            std::future::pending().await
        } else {
            Ok(())
        }
    }
    async fn start(&mut self, _: Cursor) -> Result<(), Closed> {
        if self.stage == 1 {
            std::future::pending().await
        } else {
            Ok(())
        }
    }
    async fn next(&mut self) -> Result<Option<LedgerRow>, Closed> {
        std::future::pending().await
    }
    fn release(&mut self) {
        self.releases += 1;
    }
}

#[tokio::test(start_paused = true)]
async fn hung_ready_start_and_next_are_bounded_released_and_page_once() {
    for stage in 0..3 {
        let mut cp = HungControlPlane { stage, releases: 0 };
        let mut events = Vec::new();
        let result = fetch_ledger(&mut cp, &receipt(&[]), &mut |event| events.push(event)).await;
        assert_eq!(
            result.map(|image| image.rows),
            Err(Closed::CpRetriesExhausted)
        );
        assert_eq!(cp.releases, CP_MAX_ATTEMPTS as usize, "stage {stage}");
        assert_eq!(events, vec![SeedEvent::CpWaitingTooLong], "stage {stage}");
    }
}

/// Delay only the snapshot start, so a paging deadline during a read must not
/// cancel that attempt or reset its forty-second watchdog.
struct SlowControlPlane {
    attempts: usize,
    releases: usize,
    timeout_attempts: usize,
    completed: bool,
    transient_delay: Option<std::time::Duration>,
    successful_delay: std::time::Duration,
}
impl SeedControlPlane for SlowControlPlane {
    async fn ready(&mut self) -> Result<(), Closed> {
        self.attempts += 1;
        Ok(())
    }
    async fn start(&mut self, _: Cursor) -> Result<(), Closed> {
        if self.attempts <= self.timeout_attempts {
            std::future::pending().await
        } else if let Some(delay) = self.transient_delay.take() {
            tokio::time::sleep(delay).await;
            Err(Closed::CpUnavailable)
        } else {
            tokio::time::sleep(self.successful_delay).await;
            self.completed = true;
            Ok(())
        }
    }
    async fn next(&mut self) -> Result<Option<LedgerRow>, Closed> {
        Ok(None)
    }
    fn release(&mut self) {
        self.releases += 1;
    }
}

#[tokio::test(start_paused = true)]
async fn six_forty_second_timeouts_and_backoff_page_at_five_minutes_once() {
    let mut cp = SlowControlPlane {
        attempts: 0,
        releases: 0,
        timeout_attempts: 6,
        completed: false,
        transient_delay: None,
        successful_delay: std::time::Duration::from_secs(1),
    };
    let started = tokio::time::Instant::now();
    let mut events = Vec::new();
    fetch_ledger(&mut cp, &receipt(&[]), &mut |event| {
        events.push((event, tokio::time::Instant::now() - started));
    })
    .await
    .expect("seventh attempt succeeds");
    assert_eq!(
        events,
        vec![(SeedEvent::CpWaitingTooLong, CP_WAIT_PAGE_AFTER)]
    );
    assert_eq!((cp.attempts, cp.releases), (7, 7));
    assert!(cp.completed);
}

#[tokio::test(start_paused = true)]
async fn a_successful_snapshot_after_five_minutes_pages_during_the_read_without_restart() {
    let mut cp = SlowControlPlane {
        attempts: 0,
        releases: 0,
        timeout_attempts: 5,
        completed: false,
        transient_delay: Some(std::time::Duration::from_secs(30)),
        successful_delay: std::time::Duration::from_secs(20),
    };
    // Five timed-out reads plus a 30s transient failure and their backoffs
    // reach 290s. The final successful read crosses the 300s paging deadline.
    let started = tokio::time::Instant::now();
    let mut events = Vec::new();
    fetch_ledger(&mut cp, &receipt(&[]), &mut |event| {
        events.push((event, tokio::time::Instant::now() - started));
    })
    .await
    .expect("success beyond five minutes");
    assert_eq!(
        events,
        vec![(SeedEvent::CpWaitingTooLong, CP_WAIT_PAGE_AFTER)]
    );
    assert_eq!(
        tokio::time::Instant::now() - started,
        std::time::Duration::from_secs(310)
    );
    assert_eq!((cp.attempts, cp.releases), (7, 7));
    assert!(cp.completed);
}

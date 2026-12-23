//! Flush rules: counters every 60 s, changed `ingest_last` scopes every 30 s,
//! one sink call per flush, even an empty one; at shutdown full flushes until
//! the buffer is empty or [`SHUTDOWN_DRAIN`] is over, then the counters are
//! closed and what was not delivered is counted as dropped.
use super::{
    HourlyRow, InstanceId, InvalidInstanceId, Outcome, OutcomeCounters, OutcomeReport,
    OutcomeScope, OutcomeSink, ReportError, counters::Pending,
};
use chrono::{DateTime, TimeDelta, Utc};
use std::{
    future::Future,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};
use tokio::time::{Instant, MissedTickBehavior};

pub const HOURLY_FLUSH_INTERVAL: Duration = Duration::from_secs(60);
pub const LAST_FLUSH_INTERVAL: Duration = Duration::from_secs(30);
/// Short: the flush is off the ACK path but must not pile up behind a slow CP.
pub const REPORT_TIMEOUT: Duration = Duration::from_secs(2);
pub const MAX_REPORT_ROWS: usize = 1000;
/// The SQL function accepts `hour_utc` only within `[now − 2 h, now + 5 min]`.
pub const REPORT_HORIZON: TimeDelta = TimeDelta::hours(2);
/// No report of the shutdown starts later than this after the signal, so
/// the task ends within `SHUTDOWN_DRAIN + REPORT_TIMEOUT` = 6 s of it: the
/// host joins post-drain jobs for that window after listeners finish
/// (`metrilark_server::service::POST_DRAIN_TIMEOUT`), and an aborted task
/// would leave its rows uncounted. A flush that was in flight at the signal
/// ends within [`REPORT_TIMEOUT`], well before this.
pub const SHUTDOWN_DRAIN: Duration = Duration::from_secs(4);
/// Before a report that did not go through is tried again at shutdown.
pub const SHUTDOWN_RETRY_PAUSE: Duration = Duration::from_millis(250);

/// What a shutdown could not deliver, for the log of the process that is
/// about to exit with its metrics. Rows still in the buffer when the
/// shutdown ended are counted with `reason="shutdown"` in
/// `ingest_outcome_dropped_total` and `ingest_outcome_last_dropped_total`;
/// counters of a report that ended ambiguous during the shutdown are
/// counted with `reason="ambiguous"` and are in `events` here too.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Undelivered {
    /// Events of the counters that were never reported.
    pub events: u64,
    /// `ingest_last` scopes whose marks were never reported.
    pub last_rows: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlushKind {
    /// Changed `ingest_last` scopes only; `hourly` goes out empty.
    LastOnly,
    /// Counters and changed `ingest_last` scopes.
    Full,
}
impl FlushKind {
    /// Ticks are [`LAST_FLUSH_INTERVAL`] apart; every second one carries the
    /// counters, which makes them [`HOURLY_FLUSH_INTERVAL`] apart.
    pub fn at_tick(tick: u64) -> Self {
        if tick.is_multiple_of(2) {
            Self::Full
        } else {
            Self::LastOnly
        }
    }
}

/// How one flush ended; the delta is already settled when this is returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flushed {
    Reported,
    Refused,
    Ambiguous,
}

type RowKey = (OutcomeScope, DateTime<Utc>, Outcome);
fn key(row: &HourlyRow) -> RowKey {
    (row.scope, row.hour_utc, row.outcome)
}

pub struct OutcomeReporter<S> {
    counters: Arc<OutcomeCounters>,
    sink: S,
    instance_id: InstanceId,
    /// Key of the last row a limited flush sent. The next limited flush starts
    /// after it: a fixed sort order alone would always leave the same scopes
    /// past the limit, and their counters would expire unsent.
    resume_after: Mutex<Option<RowKey>>,
    /// The same place in the `ingest_last` rows.
    resume_last_after: Mutex<Option<OutcomeScope>>,
}
impl<S> std::fmt::Debug for OutcomeReporter<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutcomeReporter")
            .field("instance_id", &self.instance_id)
            .finish_non_exhaustive()
    }
}
impl<S: OutcomeSink> OutcomeReporter<S> {
    pub fn new(
        counters: Arc<OutcomeCounters>,
        sink: S,
        instance_id: &str,
    ) -> Result<Self, InvalidInstanceId> {
        Ok(Self {
            counters,
            sink,
            instance_id: InstanceId::parse(instance_id)?,
            resume_after: Mutex::new(None),
            resume_last_after: Mutex::new(None),
        })
    }
    /// Takes the delta, sends one report and settles the result: success sets
    /// `ingest_report_last_success_timestamp`, a refusal returns the delta to
    /// the buffer, an ambiguous result (or the timeout) drops the counters.
    pub async fn flush(&self, kind: FlushKind, now: DateTime<Utc>) -> Flushed {
        self.report(kind, now).await.0
    }
    /// One flush, and the events of its counters dropped as ambiguous.
    async fn report(&self, kind: FlushKind, now: DateTime<Utc>) -> (Flushed, u64) {
        let report = self.prepare(self.counters.take(kind), now);
        let call = self.sink.report(self.instance_id.as_str(), &report);
        let result = tokio::time::timeout(REPORT_TIMEOUT, call)
            .await
            .unwrap_or(Err(ReportError::Ambiguous));
        self.settle(report, result, now)
    }
    /// The flushes of a shutdown that is signalled now; see [`Self::drain_from`].
    pub async fn drain(&self) -> Undelivered {
        self.drain_from(Instant::now(), 0).await
    }
    /// The flushes of a shutdown signalled at `signal`: full reports until
    /// the buffer is empty, the first of them even for an empty buffer. A
    /// report that did not go through is tried again after
    /// [`SHUTDOWN_RETRY_PAUSE`]; none starts later than [`SHUTDOWN_DRAIN`]
    /// after the signal. Then the counters are closed: what is left, and
    /// whatever a request still counts afterwards, is dropped and counted.
    /// `ambiguous`: events a flush in flight at the signal has already
    /// dropped as ambiguous; they belong to what this shutdown lost.
    async fn drain_from(&self, signal: Instant, mut ambiguous: u64) -> Undelivered {
        let deadline = signal + SHUTDOWN_DRAIN;
        while Instant::now() < deadline {
            let (flushed, dropped) = self.report(FlushKind::Full, Utc::now()).await;
            ambiguous = ambiguous.saturating_add(dropped);
            if self.counters.is_empty() {
                break;
            }
            if flushed != Flushed::Reported {
                // No pause that no retry can follow.
                if Instant::now() + SHUTDOWN_RETRY_PAUSE >= deadline {
                    break;
                }
                tokio::time::sleep(SHUTDOWN_RETRY_PAUSE).await;
            }
        }
        let left = self.counters.close();
        Undelivered {
            events: left.events.saturating_add(ambiguous),
            last_rows: left.last_rows,
        }
    }
    fn settle(
        &self,
        report: OutcomeReport,
        result: Result<(), ReportError>,
        now: DateTime<Utc>,
    ) -> (Flushed, u64) {
        match result {
            Ok(()) => {
                metrics::gauge!("ingest_report_last_success_timestamp").set(now.timestamp() as f64);
                (Flushed::Reported, 0)
            }
            Err(ReportError::Refused) => {
                self.counters.restore(report.hourly, report.last);
                (Flushed::Refused, 0)
            }
            Err(ReportError::Ambiguous) => {
                let dropped = drop_events("ambiguous", &report.hourly);
                // `ingest_last` is a GREATEST upsert: sending it again cannot
                // double anything, so its marks are kept for the next flush.
                self.counters.restore(Vec::new(), report.last);
                (Flushed::Ambiguous, dropped)
            }
        }
    }
}

impl<S> OutcomeReporter<S> {
    /// Drops rows the SQL function would refuse as too old. One call carries at
    /// most [`MAX_REPORT_ROWS`] rows, counters first; the rows past the limit
    /// go back to the buffer for the next flush.
    fn prepare(&self, pending: Pending, now: DateTime<Utc>) -> OutcomeReport {
        let (hourly, last) = pending.into_rows();
        let horizon = now - REPORT_HORIZON;
        let (fresh, expired): (Vec<_>, Vec<_>) =
            hourly.into_iter().partition(|row| row.hour_utc >= horizon);
        drop_events("expired", &expired);
        let hourly = rotate(&self.resume_after, fresh, MAX_REPORT_ROWS, key);
        // Counters expire, the `ingest_last` marks do not: they take what is left.
        let room = MAX_REPORT_ROWS - hourly.sent.len();
        let last = rotate(&self.resume_last_after, last, room, |row| row.scope);
        self.counters.restore(hourly.deferred, last.deferred);
        OutcomeReport {
            hourly: hourly.sent,
            last: last.sent,
        }
    }
}

/// [`select`] continuing after the key the previous limited flush ended on.
fn rotate<T: Copy, K: Ord + Copy>(
    resume_after: &Mutex<Option<K>>,
    rows: Vec<T>,
    limit: usize,
    key: fn(&T) -> K,
) -> Selection<T, K> {
    let mut resume_after = resume_after.lock().unwrap_or_else(PoisonError::into_inner);
    let selection = select(rows, limit, *resume_after, key);
    *resume_after = selection.resume_after;
    selection
}

struct Selection<T, K> {
    sent: Vec<T>,
    deferred: Vec<T>,
    resume_after: Option<K>,
}
/// At most `limit` of `rows` (sorted by key), taken in key order starting
/// after `after` and wrapping around; `sent` is sorted by key again.
fn select<T: Copy, K: Ord + Copy>(
    rows: Vec<T>,
    limit: usize,
    after: Option<K>,
    key: fn(&T) -> K,
) -> Selection<T, K> {
    if rows.len() <= limit {
        return Selection {
            // A flush that carried no rows of this kind (the counters stay in
            // the buffer on a `LastOnly` tick) must not lose the place: the
            // ticks alternate, and a reset here would make every limited
            // flush start from the first key again.
            resume_after: after.filter(|_| rows.is_empty()),
            sent: rows,
            deferred: Vec::new(),
        };
    }
    let start = after.map_or(0, |after| rows.partition_point(|row| key(row) <= after));
    let (before, from) = rows.split_at(start % rows.len());
    let rotated: Vec<T> = from.iter().chain(before).copied().collect();
    let (taken, deferred) = rotated.split_at(limit);
    let mut sent = taken.to_vec();
    sent.sort_by_key(key);
    Selection {
        sent,
        deferred: deferred.to_vec(),
        // Nothing was taken: keep the place for the flush that has room.
        resume_after: taken.last().map(key).or(after),
    }
}
/// Counts the events of `rows` as dropped; returns how many they were.
fn drop_events(reason: &'static str, rows: &[HourlyRow]) -> u64 {
    let events = rows
        .iter()
        .map(|row| row.events)
        .fold(0_u64, u64::saturating_add);
    if events > 0 {
        metrics::counter!("ingest_outcome_dropped_total", "reason" => reason).increment(events);
    }
    events
}

/// The flush task: a tick every [`LAST_FLUSH_INTERVAL`], and when `shutdown`
/// resolves, the drain of [`OutcomeReporter::drain`], timed from that
/// instant. A flush in progress is never cancelled: its delta would be lost
/// without settling. Registered by the ingest binary in 3-06 as a host
/// post-drain job so it stops only after listeners finish: in-flight
/// requests at the signal still settle into the counters and leave with the
/// shutdown drain.
pub async fn run<S, F>(reporter: OutcomeReporter<S>, shutdown: F) -> Undelivered
where
    S: OutcomeSink,
    F: Future<Output = ()>,
{
    let mut ticker =
        tokio::time::interval_at(Instant::now() + LAST_FLUSH_INTERVAL, LAST_FLUSH_INTERVAL);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut shutdown = Box::pin(shutdown);
    let mut tick: u64 = 0;
    loop {
        tokio::select! {
            () = &mut shutdown => break,
            _ = ticker.tick() => {}
        }
        tick = tick.wrapping_add(1);
        let flush = reporter.report(FlushKind::at_tick(tick), Utc::now());
        tokio::pin!(flush);
        tokio::select! {
            _ = &mut flush => {}
            // The signal came during this flush: the flush still ends, and
            // the drain counts its time from the signal, not from the end
            // of the flush.
            () = &mut shutdown => {
                let signal = Instant::now();
                let (_, ambiguous) = flush.await;
                return reporter.drain_from(signal, ambiguous).await;
            }
        }
    }
    reporter.drain().await
}

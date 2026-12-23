//! Bounded in-memory delta of the outcome counters and of `ingest_last`.
//! The critical sections never await, so the ACK path never waits for I/O.
use super::{HourlyRow, LastRow, Outcome, OutcomeScope, Tally, Undelivered, flush::FlushKind};
use chrono::{DateTime, DurationRound, TimeDelta, Utc};
use std::{
    collections::BTreeMap,
    sync::{Mutex, MutexGuard, PoisonError},
};

/// Ceiling of `(scope, hour_utc, outcome)` rows held between flushes.
pub const MAX_HOURLY_ROWS: usize = 20_000;
/// Ceiling of changed `ingest_last` scopes held between flushes.
pub const MAX_LAST_ROWS: usize = 20_000;

type HourlyKey = (OutcomeScope, DateTime<Utc>, Outcome);

pub struct OutcomeCounters {
    pending: Mutex<Pending>,
    max_hourly_rows: usize,
    max_last_rows: usize,
}
impl std::fmt::Debug for OutcomeCounters {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OutcomeCounters([redacted])")
    }
}
impl Default for OutcomeCounters {
    fn default() -> Self {
        Self::new()
    }
}

/// Everything changed since the last flush. `ingest_last` keeps only changed
/// scopes: the SQL side applies `GREATEST`, so an unchanged scope has nothing
/// to send and costs no memory.
#[derive(Debug, Default)]
pub(super) struct Pending {
    hourly: BTreeMap<HourlyKey, u64>,
    last: BTreeMap<OutcomeScope, Marks>,
    /// Set by [`OutcomeCounters::close`]: nothing will flush any more, so
    /// whatever is counted from now on is dropped at once and counted as such.
    closed: bool,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Marks {
    accepted_at: Option<DateTime<Utc>>,
    rejected_at: Option<DateTime<Utc>>,
    reject_code: Option<Outcome>,
}
impl Marks {
    /// Marks only grow; the code goes with the later rejection, ties keep self.
    fn merge(self, other: Self) -> Self {
        let (rejected_at, reject_code) = if other.rejected_at > self.rejected_at {
            (other.rejected_at, other.reject_code)
        } else {
            (self.rejected_at, self.reject_code)
        };
        Self {
            accepted_at: self.accepted_at.max(other.accepted_at),
            rejected_at,
            reject_code,
        }
    }
    fn of(tally: &Tally, now: DateTime<Utc>) -> Option<Self> {
        let accepted_at = (tally.events(Outcome::Accepted) > 0).then_some(now);
        let rejected = tally.has_rejected();
        let marks = Self {
            accepted_at,
            rejected_at: rejected.then_some(now),
            reject_code: tally.last_reject().filter(|_| rejected),
        };
        (marks != Self::default()).then_some(marks)
    }
}

/// What a merge into the buffer could not keep, and why: the buffer is full
/// (`overflow`) or closed (`shutdown`).
#[derive(Clone, Copy, Debug)]
struct Lost {
    events: u64,
    last_rows: u64,
    reason: &'static str,
}
impl Lost {
    fn emit(self) {
        if self.events > 0 {
            metrics::counter!("ingest_outcome_dropped_total", "reason" => self.reason)
                .increment(self.events);
        }
        if self.last_rows > 0 {
            metrics::counter!("ingest_outcome_last_dropped_total", "reason" => self.reason)
                .increment(self.last_rows);
        }
    }
}

impl OutcomeCounters {
    pub fn new() -> Self {
        Self::with_limits(MAX_HOURLY_ROWS, MAX_LAST_ROWS)
    }
    pub fn with_limits(max_hourly_rows: usize, max_last_rows: usize) -> Self {
        Self {
            pending: Mutex::new(Pending::default()),
            max_hourly_rows,
            max_last_rows,
        }
    }
    /// `now` is the ingestion clock at the response; it picks the hour bucket.
    pub(crate) fn record(&self, scope: OutcomeScope, tally: &Tally, now: DateTime<Utc>) {
        let hour = hour_start(now);
        let hourly = tally
            .counted()
            .map(|(outcome, events)| ((scope, hour, outcome), events));
        let last = Marks::of(tally, now).map(|marks| (scope, marks));
        self.merge(hourly, last).emit();
        if tally.unknown() > 0 {
            metrics::counter!("ingest_outcome_dropped_total", "reason" => "unknown_code")
                .increment(tally.unknown());
        }
    }
    pub(super) fn take(&self, kind: FlushKind) -> Pending {
        let mut pending = self.lock();
        let hourly = match kind {
            FlushKind::Full => std::mem::take(&mut pending.hourly),
            FlushKind::LastOnly => BTreeMap::new(),
        };
        Pending {
            hourly,
            last: std::mem::take(&mut pending.last),
            closed: false,
        }
    }
    pub(super) fn is_empty(&self) -> bool {
        let pending = self.lock();
        pending.hourly.is_empty() && pending.last.is_empty()
    }
    /// Ends the counting at shutdown: empties the buffer, counts what no
    /// flush will report, and from now on drops and counts every new record
    /// the same way. A request that ends after this is not lost unseen.
    pub(super) fn close(&self) -> Undelivered {
        let closed = Pending {
            closed: true,
            ..Pending::default()
        };
        let pending = std::mem::replace(&mut *self.lock(), closed);
        let lost = Lost {
            events: pending
                .hourly
                .values()
                .copied()
                .fold(0, u64::saturating_add),
            last_rows: u64::try_from(pending.last.len()).unwrap_or(u64::MAX),
            reason: "shutdown",
        };
        lost.emit();
        Undelivered {
            events: lost.events,
            last_rows: lost.last_rows,
        }
    }
    /// Returns unsent rows after a refused report, within the same ceilings.
    pub(super) fn restore(&self, hourly: Vec<HourlyRow>, last: Vec<LastRow>) {
        let hourly = hourly
            .into_iter()
            .map(|row| ((row.scope, row.hour_utc, row.outcome), row.events));
        let last = last.into_iter().map(|row| {
            let marks = Marks {
                accepted_at: row.last_accepted_at,
                rejected_at: row.last_rejected_at,
                reject_code: row.last_reject_code,
            };
            (row.scope, marks)
        });
        self.merge(hourly, last).emit();
    }
    fn merge(
        &self,
        hourly: impl IntoIterator<Item = (HourlyKey, u64)>,
        last: impl IntoIterator<Item = (OutcomeScope, Marks)>,
    ) -> Lost {
        let mut pending = self.lock();
        if pending.closed {
            let events = hourly.into_iter().map(|(_, events)| events);
            return Lost {
                events: events.fold(0, u64::saturating_add),
                last_rows: u64::try_from(last.into_iter().count()).unwrap_or(u64::MAX),
                reason: "shutdown",
            };
        }
        let events = hourly
            .into_iter()
            .map(|(key, events)| add_hourly(&mut pending.hourly, self.max_hourly_rows, key, events))
            .fold(0_u64, u64::saturating_add);
        let last_rows = last
            .into_iter()
            .filter(|(scope, marks)| {
                !mark_last(&mut pending.last, self.max_last_rows, *scope, *marks)
            })
            .count();
        Lost {
            events,
            last_rows: u64::try_from(last_rows).unwrap_or(u64::MAX),
            reason: "overflow",
        }
    }
    fn lock(&self) -> MutexGuard<'_, Pending> {
        // A panic elsewhere cannot leave a counter half-written: keep counting.
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Pending {
    pub(super) fn into_rows(self) -> (Vec<HourlyRow>, Vec<LastRow>) {
        let hourly = self
            .hourly
            .into_iter()
            .map(|((scope, hour_utc, outcome), events)| HourlyRow {
                scope,
                hour_utc,
                outcome,
                events,
            })
            .collect();
        let last = self
            .last
            .into_iter()
            .map(|(scope, marks)| LastRow {
                scope,
                last_accepted_at: marks.accepted_at,
                last_rejected_at: marks.rejected_at,
                last_reject_code: marks.reject_code,
            })
            .collect();
        (hourly, last)
    }
}

/// Adds to an existing row or opens a new one below the ceiling; returns the
/// events that did not fit.
fn add_hourly(
    hourly: &mut BTreeMap<HourlyKey, u64>,
    ceiling: usize,
    key: HourlyKey,
    events: u64,
) -> u64 {
    if let Some(total) = hourly.get_mut(&key) {
        *total = total.saturating_add(events);
        return 0;
    }
    if hourly.len() >= ceiling {
        return events;
    }
    hourly.insert(key, events);
    0
}
/// Returns false when a new scope did not fit under the ceiling.
fn mark_last(
    last: &mut BTreeMap<OutcomeScope, Marks>,
    ceiling: usize,
    scope: OutcomeScope,
    marks: Marks,
) -> bool {
    if let Some(current) = last.get_mut(&scope) {
        *current = current.merge(marks);
        return true;
    }
    if last.len() >= ceiling {
        return false;
    }
    last.insert(scope, marks);
    true
}
fn hour_start(now: DateTime<Utc>) -> DateTime<Utc> {
    // Truncating a real clock reading to the hour cannot overflow.
    now.duration_trunc(TimeDelta::hours(1)).unwrap_or(now)
}

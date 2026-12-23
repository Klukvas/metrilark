//! Time arithmetic of the key lifecycle on primary clocks (ADR-0001 §5).
//!
//! A leaf `[t, t+1h)` of window W is due at `t+1h+W+5min`. The event leaf of
//! hour t and the business leaf of hour `t-72h` are due at the same instant, so
//! one round serves that pair. The healthy upper bound of the first row of a
//! leaf is `t+W+93min` (60+5+1+25+1+1) and the privacy deadline `t+W+2h`.
use super::timings::LifecycleTimings;
use crate::journal_readback::derived_uuid;
use chrono::{DateTime, Duration as Span, Utc};
use uuid::Uuid;

pub const WIDTH_MIN: i64 = 60;
pub const GUARD_MIN: i64 = 5;
pub const DISPATCH_MIN: i64 = 1;
pub const ROUND_MIN: i64 = 25;
pub const STANDBY_MIN: i64 = 1;
pub const CLOCK_RESERVE_MIN: i64 = 1;
pub const PRIVACY_MIN: i64 = 120;
pub const EVENT_WINDOW_H: i64 = 96;
pub const BUSINESS_WINDOW_H: i64 = 168;
/// Hours between the two leaves of one round: 168 h - 96 h.
pub const PAIR_OFFSET_H: i64 = BUSINESS_WINDOW_H - EVENT_WINDOW_H;
/// Forward precreation horizon and the low-margin signal.
pub const PRECREATE_H: i64 = 72;
pub const MARGIN_SIGNAL_H: i64 = 48;

/// Healthy bound in minutes after `t+W`: 60+5+1+25+1+1.
pub const fn healthy_bound_minutes() -> i64 {
    WIDTH_MIN + GUARD_MIN + DISPATCH_MIN + ROUND_MIN + STANDBY_MIN + CLOCK_RESERVE_MIN
}

const fn hours(h: i64) -> Span {
    Span::hours(h)
}

/// Exclusive bound of received_at of the last transaction whose lookup can
/// read the event leaf of hour `t` (and its business partner): `t+1h+W`.
pub fn read_threshold(event_hour: DateTime<Utc>) -> DateTime<Utc> {
    event_hour + hours(1) + hours(EVENT_WINDOW_H)
}

pub fn due(event_hour: DateTime<Utc>) -> DateTime<Utc> {
    read_threshold(event_hour) + Span::minutes(GUARD_MIN)
}

pub fn is_due(now: DateTime<Utc>, event_hour: DateTime<Utc>) -> bool {
    now >= due(event_hour)
}

pub fn business_hour(event_hour: DateTime<Utc>) -> DateTime<Utc> {
    event_hour - hours(PAIR_OFFSET_H)
}

pub fn healthy_bound(hour: DateTime<Utc>, window_hours: i64) -> DateTime<Utc> {
    hour + hours(window_hours) + Span::minutes(healthy_bound_minutes())
}

pub fn privacy_deadline(hour: DateTime<Utc>, window_hours: i64) -> DateTime<Utc> {
    hour + hours(window_hours) + Span::minutes(PRIVACY_MIN)
}

/// UTC-aligned hour start.
pub fn floor_hour(at: DateTime<Utc>) -> DateTime<Utc> {
    let micros = at.timestamp_micros();
    let hour = 3_600_000_000;
    DateTime::from_timestamp_micros(micros - micros.rem_euclid(hour)).unwrap_or(at)
}

/// Deterministic operation of a round: dataset and event hour (UUIDv8 layout),
/// so a restart finds it without reading other tables.
pub fn operation_id(dataset_id: Uuid, event_hour: DateTime<Utc>) -> Uuid {
    derived_uuid(
        "metrilark-journal-readback-operation-v1",
        &[
            &dataset_id.to_string(),
            &event_hour.timestamp_micros().to_string(),
        ],
    )
}

/// Hours searched back from the newest event hour a capture at
/// `captured_at` can serve: a round is captured at its due or later, and a
/// capture more than 30 days late would long have been an incident.
pub const RESOLVE_BACK_H: i64 = 30 * 24;

/// The event hour of a captured round from its deterministic operation id:
/// the round of hour t is captured at `due(t)` or later, so t is at most
/// `floor(captured_at - 97h05m)`. None when no hour of the search matches.
pub fn event_hour_of(
    dataset_id: Uuid,
    operation: Uuid,
    captured_at: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let newest = floor_hour(captured_at - (due(captured_at) - captured_at));
    (0..=RESOLVE_BACK_H)
        .map(|back| newest - hours(back))
        .find(|hour| operation_id(dataset_id, *hour) == operation)
}

/// Absolute deadlines of one captured round. The manifest stores the two
/// DETACH ends (captured_at + 11/22 min); a scaled test build may only make
/// them earlier. Nothing here is renewed by a retry or a restart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Deadlines {
    pub captured_at: DateTime<Utc>,
    pub detach: [DateTime<Utc>; 2],
    pub round_end: DateTime<Utc>,
    pub standby_end: DateTime<Utc>,
}

impl Deadlines {
    pub fn new(
        captured_at: DateTime<Utc>,
        manifest_detach: [DateTime<Utc>; 2],
        timings: &LifecycleTimings,
    ) -> Self {
        let span = |d: std::time::Duration| Span::from_std(d).unwrap_or(Span::MAX);
        let window = span(timings.detach_window);
        Self {
            captured_at,
            detach: [
                manifest_detach[0].min(captured_at + window),
                manifest_detach[1].min(captured_at + window + window),
            ],
            round_end: captured_at + span(timings.round),
            standby_end: captured_at + span(timings.round) + span(timings.standby),
        }
    }

    /// Statement/transaction/lock timeout of a DETACH or FINALIZE on leaf `i`:
    /// at most one window, never past the leaf's absolute end. None: spent.
    pub fn detach_timeout(
        &self,
        leaf: usize,
        now: DateTime<Utc>,
        timings: &LifecycleTimings,
    ) -> Option<std::time::Duration> {
        let left = (self.detach[leaf] - now).to_std().ok()?;
        (!left.is_zero()).then(|| left.min(timings.detach_window))
    }
}

/// Forward work, and the deferred standby confirmations after it, run only
/// when the nearest due is at least the forward yield away. Nothing else
/// decides it: a round's state never blocks forward leaves, or a long
/// unconfirmed standby would leave inserts without a partition.
pub fn forward_allowed(
    now: DateTime<Utc>,
    next_due: Option<DateTime<Utc>>,
    timings: &LifecycleTimings,
) -> bool {
    let yield_span = Span::from_std(timings.forward_yield).unwrap_or(Span::MAX);
    next_due.is_none_or(|due| due - now >= yield_span)
}

/// A due pair the queue of the pass left without a capture (its round
/// failed before capture, or it waited behind a round that failed before its
/// DROP) holds forward work and the deferred standby confirmations: the next
/// pass takes it first. The hold ends at its dispatch deadline; past it the
/// pair is late whatever the pass does, and a longer hold would only starve
/// forward leaves.
pub fn holds_for_dispatch(
    now: DateTime<Utc>,
    due: DateTime<Utc>,
    timings: &LifecycleTimings,
) -> bool {
    now <= due + Span::from_std(timings.dispatch).unwrap_or(Span::MAX)
}

/// Expected length of one deferred standby confirmation started at `now`:
/// the waits `readback_step` bounds with client timeouts, i.e. the replay
/// wait (the whole standby budget up to `standby_end`, since a hung attempt
/// is only cut by its own timeout; one short probe after it), the SQL witness
/// timeout and the actor budget (what is left until `standby_end`, never
/// below its floor). The primary queries of the same drive have no client
/// timeout and are not counted: a hung primary can outlast this figure.
pub fn confirmation_worst_case(
    now: DateTime<Utc>,
    standby_end: DateTime<Utc>,
    timings: &LifecycleTimings,
) -> std::time::Duration {
    let left = (standby_end - now).to_std().unwrap_or_default();
    let replay = if now > standby_end {
        timings.replay_probe()
    } else {
        timings.standby
    };
    replay + timings.witness_timeout() + LifecycleTimings::actor_budget(left)
}

/// Admission of a deferred confirmation: the nearest due pair is at least
/// the forward yield and at least the confirmation's expected length away.
/// An estimate, with the limit named at `confirmation_worst_case`: a primary
/// that hangs after admission (also on the record written after the actor)
/// can still carry the confirmation past that pair; the readback only yields
/// cooperatively before its long steps.
pub fn confirmation_allowed(
    now: DateTime<Utc>,
    next_due: Option<DateTime<Utc>>,
    standby_end: DateTime<Utc>,
    timings: &LifecycleTimings,
) -> bool {
    let needed = timings
        .forward_yield
        .max(confirmation_worst_case(now, standby_end, timings));
    let needed = Span::from_std(needed).unwrap_or(Span::MAX);
    next_due.is_none_or(|due| due - now >= needed)
}

/// The local monotonic instant of `due`, bound to the instant `read_at` the
/// primary clock was read as `now`. `read_at` is taken before the query is
/// sent, so any later wait (the query itself, discovery) only makes the
/// result earlier than the true instant, never later.
/// None when the instant is not representable: a due that far away leaves
/// nothing to yield to, so there is no limit.
pub fn local_deadline(
    read_at: tokio::time::Instant,
    now: DateTime<Utc>,
    due: DateTime<Utc>,
) -> Option<tokio::time::Instant> {
    deadline_after(read_at, (due - now).to_std().unwrap_or_default())
}

/// `read_at + left`, or None where the monotonic clock cannot represent it.
pub fn deadline_after(
    read_at: tokio::time::Instant,
    left: std::time::Duration,
) -> Option<tokio::time::Instant> {
    read_at.checked_add(left)
}

/// Whether a long step of a deferred confirmation may still start: `left`
/// is the time until the nearest due pair (None: no pair, no limit), and
/// `needed` the longest the step can take.
pub fn step_fits(left: Option<std::time::Duration>, needed: std::time::Duration) -> bool {
    left.is_none_or(|left| left >= needed)
}

/// Dispatch started (captured) later than due + 1 min.
pub fn dispatch_late(
    captured_at: DateTime<Utc>,
    event_hour: DateTime<Utc>,
    timings: &LifecycleTimings,
) -> bool {
    captured_at > due(event_hour) + Span::from_std(timings.dispatch).unwrap_or(Span::MAX)
}

/// A zero main-segment-0 tombstone older than 2 x checkpoint_timeout after
/// the DROP COMMIT: an observed signal for 4-08, outside the privacy boundary.
pub fn tombstone_overdue(
    present: usize,
    dropped_at: DateTime<Utc>,
    now: DateTime<Utc>,
    checkpoint_timeout_s: i64,
) -> bool {
    present > 0 && now - dropped_at > Span::seconds(checkpoint_timeout_s.saturating_mul(2))
}

#[cfg(test)]
mod tests;

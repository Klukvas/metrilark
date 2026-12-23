//! Crash-restart accounting on the `journal.worker_restart` row (ADR-0006 §9).
//!
//! The row holds one position and a counter. Two readings, told apart by the
//! position the row holds:
//!
//! - **at the cursor** — `restarts` process starts at the cursor so far;
//! - **ahead of the cursor, inside the current fetch window** — single-row
//!   mode over a packet the worker kept crashing on: the position is the end
//!   of that packet, `restarts` counts starts at the current cursor within it.
//!
//! So single-row mode survives the crash it exists to localize without a new
//! column: after 3 crashes on a packet the worker goes one record at a time
//! until the cursor passes the packet's end, and two further crashes on one
//! record inside the range quarantine exactly that record (one is not enough:
//! it may be an unrelated process death). Idle cycles count nothing. A row ahead of the
//! cursor but outside the fetch window (cursor rewound, profile changed) is
//! stale and read as a plain counter.

use sqlx::PgConnection;
use tracing::warn;

use crate::journal::cas;
use crate::journal::read::{LoadedEvent, Origin};
use crate::journal::restart::{RestartError, RestartState, bump, load};
use crate::resilience::SINGLE_ROW_AFTER_RESTARTS;

/// 1 while the cursor is inside a single-row range, 0 outside (from the durable
/// `worker_restart` row, so a restarted process reads it back). Set only by
/// cycles that have a packet: an idle cycle changes nothing.
pub const SINGLE_ROW_MODE_GAUGE: &str = "processing_single_row_mode";
/// Entries into single-row mode: three process starts at one position.
pub const SINGLE_ROW_ENTERED_COUNTER: &str = "processing_worker_restart_single_row_total";

/// A journal position `(txid, seq)`; `None` is the bottom.
pub type JournalPosition = (Option<u64>, Option<i64>);

/// Starts at one cursor position, as the `worker_restart` row returns them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PositionStarts {
    /// Processes that began work at this position, this one included.
    pub starts: i16,
    /// End of the single-row range the cursor is in, if any.
    pub single_row_until: Option<(u64, i64)>,
    /// True when this call counted the start, i.e. the first cycle of this
    /// process at the position.
    pub bumped: bool,
}

impl PositionStarts {
    /// Nothing to process, nothing counted.
    pub const IDLE: Self = Self {
        starts: 0,
        single_row_until: None,
        bumped: false,
    };

    /// Publishes [`SINGLE_ROW_MODE_GAUGE`] for a cycle that had `packet_len`
    /// records; an idle cycle (no packet) keeps the last value.
    pub fn publish_single_row_mode(self, packet_len: usize) {
        if packet_len > 0 {
            let on = self.single_row_until.is_some();
            metrics::gauge!(SINGLE_ROW_MODE_GAUGE).set(if on { 1.0 } else { 0.0 });
        }
    }

    /// Starts that ended without moving the cursor: the crashes before this one.
    pub fn restarts(self) -> i16 {
        self.starts.saturating_sub(1)
    }
}

/// What the cycle reads from the journal before counting its start.
#[derive(Debug, Clone, Copy)]
pub struct StartContext<'a> {
    pub cursor: JournalPosition,
    /// Every record fetched after the cursor (the fetch window).
    pub fetched: &'a [LoadedEvent],
    /// The packet a normal cycle would build from `fetched`.
    pub packet: &'a [LoadedEvent],
}

/// The `worker_restart` row: PostgreSQL in production, in memory in tests.
pub(crate) trait RestartStore {
    async fn load(&mut self) -> Result<Option<RestartState>, RestartError>;
    /// Same position → `restarts + 1`, else `(at, 1)`; returns `restarts`.
    async fn bump(&mut self, at: JournalPosition) -> Result<i16, RestartError>;
    /// `(at, 0)`.
    async fn reset(&mut self, at: JournalPosition) -> Result<(), RestartError>;
}

struct PgRestartStore<'a> {
    conn: &'a mut PgConnection,
    origin: &'a Origin,
}

impl RestartStore for PgRestartStore<'_> {
    async fn load(&mut self) -> Result<Option<RestartState>, RestartError> {
        load(self.conn, self.origin).await
    }

    async fn bump(&mut self, at: JournalPosition) -> Result<i16, RestartError> {
        bump(self.conn, self.origin, at.0, at.1).await
    }

    async fn reset(&mut self, at: JournalPosition) -> Result<(), RestartError> {
        cas::reset_worker_restart(self.conn, self.origin, at.0, at.1)
            .await
            .map_err(|error| match error {
                cas::CasError::Sql(error) => RestartError::Sql(error),
                cas::CasError::Refused | cas::CasError::TooManyOrgs(_) => {
                    RestartError::ResetRefused
                }
            })
    }
}

/// Counts process starts at a position rather than cycle attempts.
///
/// The counter must only see crashes (ADR-0006 §9): a cycle that fails and
/// returns an error (analytics store down, CAS race) is retried by the same
/// process and must not push the position toward single-row mode and crash
/// quarantine (gate 3-08 m2). The job keeps one tracker for its lifetime, so
/// only the first cycle of a process at a position counts; a fresh tracker is
/// a fresh process.
#[derive(Debug, Default)]
pub struct RestartTracker {
    seen: Option<(Origin, JournalPosition, PositionStarts)>,
}

impl RestartTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Count this process's start at the cursor once; reuse it after.
    pub async fn starts_at(
        &mut self,
        conn: &mut PgConnection,
        origin: &Origin,
        context: StartContext<'_>,
    ) -> Result<PositionStarts, RestartError> {
        let mut store = PgRestartStore { conn, origin };
        self.starts_with(&mut store, origin, context).await
    }

    /// [`RestartTracker::starts_at`] against any store (tests use memory).
    pub(crate) async fn starts_with<S: RestartStore>(
        &mut self,
        store: &mut S,
        origin: &Origin,
        context: StartContext<'_>,
    ) -> Result<PositionStarts, RestartError> {
        // An idle cycle (empty checkpoint only) has no record to crash on:
        // counting it would let a few idle deploys force single-row mode.
        if context.packet.is_empty() {
            return Ok(PositionStarts::IDLE);
        }
        if let Some(seen) = self.remembered(origin, context.cursor) {
            return Ok(PositionStarts {
                bumped: false,
                ..seen
            });
        }
        let starts = count_start(store, context).await?;
        self.seen = Some((origin.clone(), context.cursor, starts));
        Ok(starts)
    }

    fn remembered(&self, origin: &Origin, cursor: JournalPosition) -> Option<PositionStarts> {
        match &self.seen {
            Some((seen_origin, seen_cursor, starts))
                if seen_origin == origin && *seen_cursor == cursor =>
            {
                Some(*starts)
            }
            _ => None,
        }
    }
}

async fn count_start<S: RestartStore>(
    store: &mut S,
    context: StartContext<'_>,
) -> Result<PositionStarts, RestartError> {
    let row = store.load().await?;
    if let Some(end) = live_range_end(row, context.fetched) {
        return range_start(store, end).await;
    }
    let starts = store.bump(context.cursor).await?;
    let restarts = starts.saturating_sub(1);
    match context.packet.last() {
        Some(last) if restarts >= SINGLE_ROW_AFTER_RESTARTS => {
            warn!(
                target: "metrilark_processing::journal",
                code = "worker_restart_single_row",
                "worker restarted 3 times at one journal position; one record at a time"
            );
            metrics::counter!(SINGLE_ROW_ENTERED_COUNTER).increment(1);
            let end = (last.journal_txid, last.journal_seq);
            store.reset((Some(end.0), Some(end.1))).await?;
            range_start(store, end).await
        }
        _ => Ok(PositionStarts {
            starts,
            single_row_until: None,
            bumped: true,
        }),
    }
}

/// Count a start at the current cursor inside the single-row range `..=end`.
async fn range_start<S: RestartStore>(
    store: &mut S,
    end: (u64, i64),
) -> Result<PositionStarts, RestartError> {
    let starts = store.bump((Some(end.0), Some(end.1))).await?;
    Ok(PositionStarts {
        starts,
        single_row_until: Some(end),
        bumped: true,
    })
}

/// The range end the row holds, if it is still ahead inside the fetch window.
fn live_range_end(row: Option<RestartState>, fetched: &[LoadedEvent]) -> Option<(u64, i64)> {
    let row = row?;
    let end = (row.txid?, row.seq?);
    fetched
        .iter()
        .any(|event| (event.journal_txid, event.journal_seq) == end)
        .then_some(end)
}

/// Where the CAS leaves the row: at the new cursor, or at the range end while
/// the cursor is still inside the single-row range.
pub fn row_after_cas(
    next: JournalPosition,
    single_row_until: Option<(u64, i64)>,
) -> JournalPosition {
    match (next, single_row_until) {
        ((Some(txid), Some(seq)), Some(end)) if (txid, seq) < end => (Some(end.0), Some(end.1)),
        _ => next,
    }
}

#[cfg(test)]
pub(crate) mod fake {
    use super::*;

    /// In-memory `worker_restart` row with the semantics of `restart::bump`
    /// and `cas::reset_worker_restart`.
    #[derive(Debug, Default)]
    pub(crate) struct FakeRestartRow {
        pub(crate) row: Option<(JournalPosition, i16)>,
        pub(crate) bumps: u32,
    }

    impl RestartStore for FakeRestartRow {
        async fn load(&mut self) -> Result<Option<RestartState>, RestartError> {
            Ok(self.row.map(|((txid, seq), restarts)| RestartState {
                restarts,
                txid,
                seq,
            }))
        }

        async fn bump(&mut self, at: JournalPosition) -> Result<i16, RestartError> {
            self.bumps += 1;
            let restarts = match self.row {
                Some((position, restarts)) if position == at => restarts + 1,
                _ => 1,
            };
            self.row = Some((at, restarts));
            Ok(restarts)
        }

        async fn reset(&mut self, at: JournalPosition) -> Result<(), RestartError> {
            self.row = Some((at, 0));
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeRestartRow;
    use super::*;
    use crate::mapping::{BillClass, EnvKind, SourceClass};
    use chrono::{TimeZone, Utc};
    use uuid::Uuid;

    fn origin(epoch: i32) -> Origin {
        Origin {
            dataset_id: Uuid::from_u128(1),
            activation_id: Uuid::from_u128(2),
            epoch,
        }
    }

    fn event(seq: i64) -> LoadedEvent {
        LoadedEvent {
            organization_id: Uuid::from_u128(1),
            project_id: Uuid::from_u128(2),
            environment_id: Uuid::from_u128(3),
            generation: 1,
            source_class: SourceClass::PublicBrowser,
            event_id: format!("evt-{seq:012}"),
            accepted_at: Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap(),
            analytic_date: chrono::NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
            batch_index: 0,
            journal_epoch: 1,
            journal_txid: 5,
            journal_seq: seq,
            schema_version: 1,
            cleaner_version: 1,
            payload_format: 1,
            late: false,
            clock_skew: false,
            has_business_key: false,
            env_kind: EnvKind::Production,
            bill_class: BillClass::Billable,
            record_bytes: 1,
            payload: Vec::new(),
        }
    }

    fn at(seq: i64) -> JournalPosition {
        (Some(5), Some(seq))
    }

    async fn start(
        row: &mut FakeRestartRow,
        tracker: &mut RestartTracker,
        cursor: i64,
        events: &[LoadedEvent],
    ) -> PositionStarts {
        let context = StartContext {
            cursor: at(cursor),
            fetched: events,
            packet: events,
        };
        tracker
            .starts_with(row, &origin(1), context)
            .await
            .expect("count start")
    }

    #[test]
    fn tracker_remembers_only_the_same_position() {
        let starts = PositionStarts {
            starts: 2,
            single_row_until: None,
            bumped: true,
        };
        let tracker = RestartTracker {
            seen: Some((origin(1), at(3), starts)),
        };
        assert_eq!(tracker.remembered(&origin(1), at(3)), Some(starts));
        assert_eq!(tracker.remembered(&origin(1), at(4)), None);
        assert_eq!(tracker.remembered(&origin(2), at(3)), None);
        assert_eq!(
            RestartTracker::new().remembered(&origin(1), (None, None)),
            None
        );
    }

    #[tokio::test]
    async fn fourth_start_enters_single_row_over_the_packet() {
        let events: Vec<_> = (11..=20).map(event).collect();
        let mut row = FakeRestartRow::default();
        for expected in 1..=3 {
            let starts = start(&mut row, &mut RestartTracker::new(), 10, &events).await;
            assert_eq!((starts.starts, starts.single_row_until), (expected, None));
        }
        let fourth = start(&mut row, &mut RestartTracker::new(), 10, &events).await;
        assert_eq!(fourth.single_row_until, Some((5, 20)));
        assert_eq!(
            fourth.starts, 1,
            "first start at the cursor inside the range"
        );
        assert_eq!(row.row, Some((at(20), 1)));
    }

    #[tokio::test]
    async fn range_survives_a_crash_and_counts_starts_at_the_cursor() {
        let events: Vec<_> = (13..=20).map(event).collect();
        let mut row = FakeRestartRow {
            row: Some((at(20), 0)),
            bumps: 0,
        };
        let first = start(&mut row, &mut RestartTracker::new(), 12, &events).await;
        assert_eq!((first.starts, first.single_row_until), (1, Some((5, 20))));
        // That process died; the next one finds the same cursor in the range.
        let second = start(&mut row, &mut RestartTracker::new(), 12, &events).await;
        assert_eq!((second.starts, second.single_row_until), (2, Some((5, 20))));
    }

    /// Gate 3-08 review m1: idle restarts (deploys with nothing to process)
    /// are not crashes; the next packet starts from a clean count.
    #[tokio::test]
    async fn idle_starts_are_not_counted() {
        let mut row = FakeRestartRow {
            row: Some((at(10), 0)),
            bumps: 0,
        };
        for _ in 0..5 {
            let idle = start(&mut row, &mut RestartTracker::new(), 10, &[]).await;
            assert_eq!(idle, PositionStarts::IDLE);
        }
        assert_eq!(row.bumps, 0);
        assert_eq!(row.row, Some((at(10), 0)));

        let events: Vec<_> = (11..=13).map(event).collect();
        let first = start(&mut row, &mut RestartTracker::new(), 10, &events).await;
        assert_eq!((first.starts, first.single_row_until), (1, None));
    }

    #[tokio::test]
    async fn row_outside_the_fetch_window_is_a_plain_counter() {
        let events: Vec<_> = (13..=20).map(event).collect();
        let mut row = FakeRestartRow {
            row: Some((at(90), 2)),
            bumps: 0,
        };
        let starts = start(&mut row, &mut RestartTracker::new(), 12, &events).await;
        assert_eq!((starts.starts, starts.single_row_until), (1, None));
        assert_eq!(row.row, Some((at(12), 1)));
    }

    #[tokio::test]
    async fn entering_single_row_counts_once_and_only_then() {
        use crate::job::metric_capture::Captured;
        let events: Vec<_> = (11..=20).map(event).collect();
        let captured = Captured::new();
        let _guard = captured.install();
        let mut row = FakeRestartRow::default();
        for _ in 0..3 {
            start(&mut row, &mut RestartTracker::new(), 10, &events).await;
        }
        assert_eq!(captured.counter(SINGLE_ROW_ENTERED_COUNTER), 0.0);
        let fourth = start(&mut row, &mut RestartTracker::new(), 10, &events).await;
        assert_eq!(captured.counter(SINGLE_ROW_ENTERED_COUNTER), 1.0);
        // The next process finds the range already open: not a new entry.
        start(&mut row, &mut RestartTracker::new(), 10, &events).await;
        assert_eq!(captured.counter(SINGLE_ROW_ENTERED_COUNTER), 1.0);
        assert!(fourth.single_row_until.is_some());
    }

    #[test]
    fn single_row_gauge_follows_the_range_and_ignores_idle_cycles() {
        use crate::job::metric_capture::Captured;
        let inside = PositionStarts {
            starts: 1,
            single_row_until: Some((5, 20)),
            bumped: true,
        };
        let outside = PositionStarts {
            single_row_until: None,
            ..inside
        };
        let captured = Captured::run(|| inside.publish_single_row_mode(3));
        assert_eq!(captured.gauge(SINGLE_ROW_MODE_GAUGE), Some(1.0));
        let captured = Captured::run(|| outside.publish_single_row_mode(3));
        assert_eq!(captured.gauge(SINGLE_ROW_MODE_GAUGE), Some(0.0));
        let captured = Captured::run(|| PositionStarts::IDLE.publish_single_row_mode(0));
        assert_eq!(
            captured.gauge(SINGLE_ROW_MODE_GAUGE),
            None,
            "idle keeps the last value"
        );
    }

    #[test]
    fn cas_keeps_the_range_until_the_cursor_reaches_its_end() {
        let end = Some((5, 20));
        assert_eq!(row_after_cas(at(13), end), at(20));
        assert_eq!(row_after_cas(at(20), end), at(20));
        assert_eq!(row_after_cas(at(13), None), at(13));
        assert_eq!(row_after_cas((None, None), end), (None, None));
    }
}

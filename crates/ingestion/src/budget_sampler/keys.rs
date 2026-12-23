//! Key accounting plan (2-01 S6, D3; ADR-0001 §9).
//!
//! * the open and the previous hour are counted every `key_refresh`
//!   (30–60 s) with one `journal.key_stats(open − 1 h, open + 1 h)` call;
//! * closed hours (every leaf hour before the previous one) are counted one
//!   hour per `closed_key_every` (1 min), round-robin: a fresh process counts
//!   each once, then the same sweep keeps reconciling (covers recounts after
//!   `journal_purge`; an over-count is the safe side);
//! * a leaf missing from `key_stats()` drops its `key_usage` rows, and rows
//!   older than 7 days are dropped as a safety net (one server statement).
//!
//! `organization_key_bytes = 225 × Σ keys` and `key_bytes = Σ total_bytes`.
use super::limits::KEY_ROW_BYTES;
use chrono::{DateTime, Duration as Span, DurationRound, Utc};
use std::time::Duration;
use tokio::time::Instant;

/// `key_usage` rows older than this are deleted (model К-37).
pub const KEY_USAGE_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyTask {
    /// `[from, to)`: the previous and the open hour; also refreshes the leaf
    /// list (`key_bytes`) and deletes vanished / expired `key_usage` rows.
    Recent {
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    },
    /// One closed hour `[hour, hour + 1 h)`.
    Closed { hour: DateTime<Utc> },
}

/// Hour start (UTC) of an instant of the primary clock.
pub fn hour_of(at: DateTime<Utc>) -> DateTime<Utc> {
    at.duration_trunc(Span::hours(1)).unwrap_or(at)
}

#[derive(Clone, Copy, Debug)]
pub struct KeyPlanner {
    refresh_every: Duration,
    closed_every: Duration,
    refreshed_at: Option<Instant>,
    closed_at: Option<Instant>,
    /// Last closed hour counted by the sweep.
    swept: Option<DateTime<Utc>>,
}

impl KeyPlanner {
    pub fn new(refresh_every: Duration, closed_every: Duration) -> Self {
        Self {
            refresh_every,
            closed_every,
            refreshed_at: None,
            closed_at: None,
            swept: None,
        }
    }

    /// Tasks due now. `leaf_hours`: hour bounds of the existing key leaves
    /// (both kinds, any order, duplicates allowed). Nothing is marked done.
    pub fn due(
        &self,
        now: Instant,
        open_hour: DateTime<Utc>,
        leaf_hours: &[DateTime<Utc>],
    ) -> Vec<KeyTask> {
        let mut tasks = Vec::new();
        if elapsed(self.refreshed_at, now, self.refresh_every) {
            tasks.push(KeyTask::Recent {
                from: open_hour - Span::hours(1),
                to: open_hour + Span::hours(1),
            });
        }
        if elapsed(self.closed_at, now, self.closed_every)
            && let Some(hour) = self.next_closed(open_hour, leaf_hours)
        {
            tasks.push(KeyTask::Closed { hour });
        }
        tasks
    }

    /// The task committed: it is not due again before its interval.
    pub fn completed(&mut self, task: KeyTask, now: Instant) {
        match task {
            KeyTask::Recent { .. } => self.refreshed_at = Some(now),
            KeyTask::Closed { hour } => {
                self.closed_at = Some(now);
                self.swept = Some(hour);
            }
        }
    }

    /// Smallest closed leaf hour after the last swept one, wrapping around.
    fn next_closed(
        &self,
        open_hour: DateTime<Utc>,
        leaf_hours: &[DateTime<Utc>],
    ) -> Option<DateTime<Utc>> {
        let previous = open_hour - Span::hours(1);
        let closed = leaf_hours
            .iter()
            .copied()
            .filter(|hour| *hour < previous && hour_of(*hour) == *hour);
        let after = self
            .swept
            .and_then(|swept| closed.clone().filter(|hour| *hour > swept).min());
        after.or_else(|| closed.min())
    }
}

fn elapsed(last: Option<Instant>, now: Instant, every: Duration) -> bool {
    last.is_none_or(|last| now.saturating_duration_since(last) >= every)
}

/// `225 × keys` with the same checked range as the `bigint` column.
pub fn organization_key_bytes(keys: i64) -> Option<i64> {
    u64::try_from(keys)
        .ok()?
        .checked_mul(KEY_ROW_BYTES)
        .and_then(|bytes| i64::try_from(bytes).ok())
}

/// `Σ total_bytes` of every leaf; `None` on a negative size or overflow.
pub fn total_key_bytes(sizes: &[i64]) -> Option<i64> {
    sizes.iter().try_fold(0_i64, |sum, size| {
        if *size < 0 {
            None
        } else {
            sum.checked_add(*size)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{KeyPlanner, KeyTask, hour_of, organization_key_bytes, total_key_bytes};
    use chrono::{DateTime, Duration as Span, TimeZone, Utc};
    use std::time::Duration;
    use tokio::time::Instant;

    fn hour(h: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 17, 0, 0, 0)
            .single()
            .expect("time")
            + Span::hours(h)
    }

    #[test]
    fn hours_truncate_to_utc_hour_starts() {
        assert_eq!(
            hour_of(hour(5) + Span::minutes(59) + Span::seconds(59)),
            hour(5)
        );
        assert_eq!(hour_of(hour(5)), hour(5));
    }

    #[test]
    fn recent_hours_are_refreshed_on_their_interval() {
        let start = Instant::now();
        let mut planner = KeyPlanner::new(Duration::from_secs(45), Duration::from_secs(60));
        let recent = KeyTask::Recent {
            from: hour(9),
            to: hour(11),
        };
        assert_eq!(
            planner.due(start, hour(10), &[]),
            vec![recent],
            "first call: due"
        );
        planner.completed(recent, start);
        assert!(
            planner
                .due(start + Duration::from_secs(44), hour(10), &[])
                .is_empty()
        );
        assert_eq!(
            planner.due(start + Duration::from_secs(45), hour(10), &[]),
            vec![recent]
        );
    }

    #[test]
    fn closed_hours_are_swept_one_per_interval_and_wrap_around() {
        let start = Instant::now();
        let mut planner = KeyPlanner::new(Duration::from_secs(45), Duration::from_secs(60));
        // Leaves: hours 6, 7, 8 (closed), 9 (previous), 10 (open), both kinds.
        let leaves = [
            hour(8),
            hour(6),
            hour(7),
            hour(9),
            hour(10),
            hour(6),
            hour(8),
        ];
        let closed = |tasks: Vec<KeyTask>| -> Vec<DateTime<Utc>> {
            tasks
                .into_iter()
                .filter_map(|task| match task {
                    KeyTask::Closed { hour } => Some(hour),
                    KeyTask::Recent { .. } => None,
                })
                .collect()
        };
        let mut now = start;
        let mut swept = Vec::new();
        for _ in 0..4 {
            let hours = closed(planner.due(now, hour(10), &leaves));
            assert_eq!(hours.len(), 1);
            planner.completed(KeyTask::Closed { hour: hours[0] }, now);
            swept.push(hours[0]);
            assert!(
                closed(planner.due(now + Duration::from_secs(59), hour(10), &leaves)).is_empty()
            );
            now += Duration::from_secs(60);
        }
        assert_eq!(swept, vec![hour(6), hour(7), hour(8), hour(6)]);
        assert!(
            closed(planner.due(now, hour(10), &[hour(9), hour(10)])).is_empty(),
            "no closed leaf"
        );
    }

    #[test]
    fn key_byte_arithmetic_is_checked() {
        assert_eq!(organization_key_bytes(4), Some(900));
        assert_eq!(organization_key_bytes(-1), None);
        assert_eq!(organization_key_bytes(i64::MAX / 225 + 1), None);
        assert_eq!(total_key_bytes(&[8_192, 16_384]), Some(24_576));
        assert_eq!(total_key_bytes(&[]), Some(0));
        assert_eq!(total_key_bytes(&[-1]), None);
        assert_eq!(total_key_bytes(&[i64::MAX, 1]), None);
    }
}

//! When a deletion job that failed a step runs again (ADR-0007 п. 13; data
//! model `deletion_job.attempts` ≤ 5 per 24 h).
//!
//! Two waits. Below [`MAX_ATTEMPTS`] the runner keeps a short wait in memory:
//! a restart forgets it, never the count, and the count stops at five. Out of
//! attempts the job is tried once a day counted from `last_failed_at`, which
//! the control plane keeps: a restart no longer buys an extra attempt (stage 5,
//! hand-over of the 4-10 gate).
use chrono::{DateTime, Utc};
use metrilark_storage::deletion_runner::jobs::MAX_ATTEMPTS;
use std::collections::HashMap;
use uuid::Uuid;

/// After a failed step the job waits this long: at most five attempts a day
/// (data model `attempts`); a restart forgets the wait, not the count.
pub const RETRY_AFTER: chrono::Duration = chrono::Duration::minutes(24 * 60 / 5);
/// A job out of attempts keeps paging and is tried once a day, so a cause
/// fixed later (a release, a recovered ClickHouse) finishes it without a hand
/// edit; the daily try keeps it within five attempts in any 24 h.
pub const EXHAUSTED_RETRY_AFTER: chrono::Duration = chrono::Duration::hours(24);

/// Whether the job may run at `now`.
///
/// Out of attempts: due once [`EXHAUSTED_RETRY_AFTER`] has passed since the
/// stored failure, exactly 24 h included; a row without one (failed before
/// the column existed) is due now, and that try stamps it. Otherwise: due once
/// the in-memory wait, if any, has run out, as before.
pub fn due(
    attempts: i32,
    last_failed_at: Option<DateTime<Utc>>,
    short_wait_until: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> bool {
    if attempts >= MAX_ATTEMPTS {
        return last_failed_at.is_none_or(|failed| now >= failed + EXHAUSTED_RETRY_AFTER);
    }
    short_wait_until.is_none_or(|until| now >= until)
}

/// The daily tries already reported, by job and stored failure time.
///
/// A due job re-enters every cycle while a step stays `Pending`; the try is
/// reported once, and again only after a new failure stamped a new time. In
/// memory: a restart reports a pending try once more. One entry per job.
#[derive(Debug, Default)]
pub struct Reported(HashMap<Uuid, Option<DateTime<Utc>>>);

impl Reported {
    /// True the first time `job` is due with this stored failure time.
    pub fn first(&mut self, job: Uuid, last_failed_at: Option<DateTime<Utc>>) -> bool {
        self.0.insert(job, last_failed_at) != Some(last_failed_at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeDelta;

    fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_797_400_000, 0).expect("moment")
    }

    fn hours_ago(hours: i64) -> Option<DateTime<Utc>> {
        Some(now() - TimeDelta::hours(hours))
    }

    #[test]
    fn the_wait_rule_table() {
        let later = Some(now() + TimeDelta::minutes(1));
        let earlier = Some(now() - TimeDelta::minutes(1));
        let cases = [
            // Below the limit only the in-memory wait counts, as before.
            (0, None, None, true, "never failed"),
            (MAX_ATTEMPTS - 1, None, later, false, "short wait running"),
            (MAX_ATTEMPTS - 1, None, earlier, true, "short wait over"),
            (
                MAX_ATTEMPTS - 1,
                hours_ago(1),
                None,
                true,
                "stored time ignored",
            ),
            (
                MAX_ATTEMPTS - 1,
                None,
                Some(now()),
                true,
                "short wait ends now",
            ),
            // Out of attempts only the stored failure counts.
            (MAX_ATTEMPTS, hours_ago(23), None, false, "failed 23 h ago"),
            (MAX_ATTEMPTS, hours_ago(25), None, true, "failed 25 h ago"),
            (MAX_ATTEMPTS, None, None, true, "no stored failure"),
            (MAX_ATTEMPTS, hours_ago(24), None, true, "exactly 24 h"),
            (
                MAX_ATTEMPTS,
                hours_ago(23),
                earlier,
                false,
                "memory cannot shorten",
            ),
            (
                MAX_ATTEMPTS,
                hours_ago(25),
                later,
                true,
                "memory cannot lengthen",
            ),
            (
                MAX_ATTEMPTS + 3,
                hours_ago(23),
                None,
                false,
                "past the limit too",
            ),
        ];
        for (attempts, failed, short, expected, case) in cases {
            assert_eq!(due(attempts, failed, short, now()), expected, "{case}");
        }
    }

    #[test]
    fn one_second_short_of_a_day_still_waits() {
        let failed = Some(now() - EXHAUSTED_RETRY_AFTER + TimeDelta::seconds(1));
        assert!(!due(MAX_ATTEMPTS, failed, None, now()));
    }

    /// The runner's order for a job out of attempts: due, then reported once.
    fn reports(
        reported: &mut Reported,
        job: Uuid,
        stamp: Option<DateTime<Utc>>,
        at: DateTime<Utc>,
    ) -> bool {
        due(MAX_ATTEMPTS, stamp, None, at) && reported.first(job, stamp)
    }

    #[test]
    fn a_pending_daily_try_is_reported_once_per_stored_failure() {
        let job = Uuid::new_v4();
        let other = Uuid::new_v4();
        let mut reported = Reported::default();
        let stamp = hours_ago(25);
        let cycles = (0..10).map(|minute| now() + TimeDelta::minutes(minute));
        let first_day: Vec<_> = cycles
            .map(|at| reports(&mut reported, job, stamp, at))
            .collect();
        assert_eq!(first_day.iter().filter(|&&reported| reported).count(), 1);
        assert!(first_day[0], "the first due cycle reports");
        assert!(reports(&mut reported, other, stamp, now()), "per job");
        // The try failed again: a new stamp, a day of waiting, one more report.
        let restamped = Some(now() + TimeDelta::minutes(10));
        let next_day = now() + TimeDelta::minutes(10) + EXHAUSTED_RETRY_AFTER;
        assert!(!reports(
            &mut reported,
            job,
            restamped,
            next_day - TimeDelta::seconds(1)
        ));
        assert!(reports(&mut reported, job, restamped, next_day));
        assert!(!reports(
            &mut reported,
            job,
            restamped,
            next_day + TimeDelta::minutes(1)
        ));
    }

    #[test]
    fn a_row_without_a_stored_failure_is_reported_once_too() {
        let job = Uuid::new_v4();
        let mut reported = Reported::default();
        assert!(reports(&mut reported, job, None, now()));
        assert!(!reports(
            &mut reported,
            job,
            None,
            now() + TimeDelta::minutes(1)
        ));
        assert!(reports(
            &mut reported,
            job,
            Some(now()),
            now() + EXHAUSTED_RETRY_AFTER
        ));
    }
}

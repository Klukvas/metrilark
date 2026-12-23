//! Replay depth of the journal (4-08 `journal_replay_depth_alert` / `_page`).
//!
//! The depth is how far back the retained event leaves reach: the lower bound
//! of the oldest leaf. The hourly size audit already lists the leaves from
//! the catalog, so the series costs no statement. The gauge carries that
//! lower bound as a Unix timestamp, not an age: an age would freeze at its
//! last value on a former leader and look shallower than it is, a timestamp
//! only looks older. The rule takes the newest value over instances.
//!
//! Only the sampler leader publishes, once per audit round (about an hour):
//! after a drop the gauge may still show the previous, older bound for up to
//! that long. A journal younger than the threshold is as shallow as it looks.
use chrono::{DateTime, Utc};

/// The oldest leaf's lower bound, `None` when the catalog lists no leaf.
pub(crate) fn oldest_lower(
    leaves: &[(DateTime<Utc>, DateTime<Utc>, i64)],
) -> Option<DateTime<Utc>> {
    leaves.iter().map(|(lower, _, _)| *lower).min()
}

/// The listing is read about hourly: a reading that is not renewed for
/// much longer means the audit is failing. Leader-only: a follower publishes
/// 0 and the leader its last reading, so a restarted follower cannot hide a
/// stale leader.
pub(crate) fn publish_reading(at: Option<DateTime<Utc>>) {
    metrics::gauge!("journal_replay_observed_timestamp_seconds")
        .set(at.map_or(0.0, |at| at.timestamp() as f64));
}

/// Held by the sampler leader: taking leadership counts as a reading (the
/// first listing follows at once), dropping it (any end of the leadership)
/// sets the series back to 0.
#[derive(Debug)]
pub(crate) struct LeaderReading;

impl LeaderReading {
    pub(crate) fn begin() -> Self {
        publish_reading(Some(Utc::now()));
        Self
    }
}

impl Drop for LeaderReading {
    fn drop(&mut self) {
        publish_reading(None);
    }
}

/// The series exists on every instance from its start, at 0.
pub(crate) fn publish_zero() {
    publish_reading(None);
}

/// Publishes the bound of the leaves just read. An empty list is not an
/// observation of depth 0: no bound is published, but the reading is renewed.
pub(crate) fn observe(leaves: &[(DateTime<Utc>, DateTime<Utc>, i64)]) {
    publish_reading(Some(Utc::now()));
    if let Some(lower) = oldest_lower(leaves) {
        metrics::gauge!("journal_replay_oldest_leaf_timestamp_seconds")
            .set(lower.timestamp() as f64);
    }
}

#[cfg(test)]
mod tests {
    use super::{LeaderReading, observe, oldest_lower, publish_zero};
    use crate::http::tests::recorder::CounterLog;
    use chrono::{DateTime, TimeDelta, Utc};

    fn hour(hours_after_epoch: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(0, 0).expect("epoch") + TimeDelta::hours(hours_after_epoch)
    }

    fn leaf(hours_after_epoch: i64) -> (DateTime<Utc>, DateTime<Utc>, i64) {
        (hour(hours_after_epoch), hour(hours_after_epoch + 1), 8192)
    }

    #[test]
    fn the_oldest_lower_bound_wins_whatever_the_order() {
        let leaves = [leaf(75), leaf(72), leaf(73), leaf(100)];
        assert_eq!(oldest_lower(&leaves), Some(hour(72)));
        assert_eq!(oldest_lower(&[]), None);
    }

    #[test]
    fn the_gauge_holds_the_bound_and_an_empty_catalog_publishes_nothing() {
        let recorder = CounterLog::default();
        let _local = metrics::set_default_local_recorder(&recorder);
        let name = "journal_replay_oldest_leaf_timestamp_seconds";
        let reading = "journal_replay_observed_timestamp_seconds";
        publish_zero();
        assert_eq!(recorder.gauge(reading), Some(0.0), "a follower publishes 0");
        let held = LeaderReading::begin();
        assert!(recorder.gauge(reading).is_some_and(|at| at > 1.0e9));
        drop(held);
        assert_eq!(recorder.gauge(reading), Some(0.0), "leadership loss resets");
        observe(&[]);
        assert_eq!(recorder.gauge(name), None, "no leaf is not depth 0");
        assert!(
            recorder.gauge(reading).is_some_and(|at| at > 1.0e9),
            "a listing renews"
        );
        observe(&[leaf(5), leaf(4), leaf(6)]);
        assert_eq!(recorder.gauge(name), Some(4.0 * 3600.0));
        observe(&[leaf(5), leaf(6)]);
        assert_eq!(recorder.gauge(name), Some(5.0 * 3600.0), "a drop moves it");
    }
}

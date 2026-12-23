//! How long a staged event leaf has waited in the «detach pending» state
//! (4-08 `journal_detach_stuck`).
//!
//! The age lives in memory of the cleanup leader: it starts when a pass first
//! sees `inhdetachpending` on the staged leaf and ends when FINALIZE succeeds
//! or the leaf is gone. A restart forgets it, so the alert fires later, never
//! falsely. The streak is keyed by the leaf's hour: a different staged leaf
//! starts over. A pause ends the streak (0). A pass that does not hold the
//! lock reports 0, so a former leader's value does not stay behind (the rule
//! takes `max` over instances), but keeps the streak, so the clock continues
//! when the host leads again with the same leaf staged. A failed read keeps
//! both the value and the streak.
use chrono::{DateTime, Utc};
use std::time::Instant;

/// The hour of the staged leaf the streak belongs to.
type Leaf = DateTime<Utc>;

#[derive(Debug, Default)]
pub(super) struct DetachWatch {
    pending: Option<(Leaf, Instant)>,
}

impl DetachWatch {
    /// One observation of the staged leaf by the lock holder: the hour of the
    /// leaf while it is pending, `None` otherwise. Returns the seconds it has
    /// been pending (0 when it is not). A different pending leaf starts a new
    /// streak.
    pub(super) fn observe(&mut self, now: Instant, pending: Option<Leaf>) -> f64 {
        let Some(leaf) = pending else {
            self.pending = None;
            return 0.0;
        };
        let (_, since) = *match &mut self.pending {
            Some(streak) if streak.0 == leaf => streak,
            slot => slot.insert((leaf, now)),
        };
        now.saturating_duration_since(since).as_secs_f64()
    }

    /// Cleanup is paused: nothing is expected to progress, the streak ends.
    pub(super) fn forget(&mut self) -> f64 {
        self.pending = None;
        0.0
    }

    /// Another host holds the lock: this instance reports 0, but the streak
    /// stays, so the clock continues if this host leads again while the same
    /// leaf is still staged.
    pub(super) fn not_leader(&self) -> f64 {
        0.0
    }
}

/// Publishes the age. The name is a literal for the rule checker.
pub(super) fn publish(seconds: f64) {
    metrics::gauge!("journal_cleanup_detach_pending_seconds").set(seconds);
}

#[cfg(test)]
mod tests {
    use super::{DetachWatch, Instant, publish};
    use crate::http::tests::recorder::CounterLog;
    use std::time::Duration;

    fn leaf(hour: i64) -> Option<chrono::DateTime<chrono::Utc>> {
        chrono::DateTime::from_timestamp(hour * 3600, 0)
    }

    #[test]
    fn age_counts_from_the_first_pending_sighting_and_ends_with_it() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut watch = DetachWatch::default();
        assert_eq!(watch.observe(at(0), None), 0.0, "nothing staged");
        assert_eq!(watch.observe(at(60), leaf(7)), 0.0, "first sighting");
        assert_eq!(watch.observe(at(120), leaf(7)), 60.0);
        assert_eq!(watch.observe(at(1860), leaf(7)), 1800.0);
        assert_eq!(watch.observe(at(1920), None), 0.0, "finalized");
        assert_eq!(watch.observe(at(1980), leaf(8)), 0.0, "a new streak");
    }

    #[test]
    fn a_different_staged_leaf_starts_a_new_streak() {
        let start = Instant::now();
        let mut watch = DetachWatch::default();
        watch.observe(start, leaf(7));
        assert_eq!(
            watch.observe(start + Duration::from_secs(900), leaf(7)),
            900.0
        );
        assert_eq!(
            watch.observe(start + Duration::from_secs(960), leaf(8)),
            0.0
        );
        assert_eq!(
            watch.observe(start + Duration::from_secs(1020), leaf(8)),
            60.0
        );
    }

    #[test]
    fn pause_ends_the_streak() {
        let start = Instant::now();
        let mut watch = DetachWatch::default();
        watch.observe(start, leaf(7));
        assert_eq!(watch.forget(), 0.0);
        assert_eq!(
            watch.observe(start + Duration::from_secs(1000), leaf(7)),
            0.0,
            "pause time is not stuck time"
        );
    }

    #[test]
    fn losing_the_lock_reports_zero_but_keeps_the_clock_for_the_same_leaf() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut watch = DetachWatch::default();
        watch.observe(at(0), leaf(7));
        assert_eq!(watch.observe(at(600), leaf(7)), 600.0);
        assert_eq!(watch.not_leader(), 0.0);
        assert_eq!(
            watch.observe(at(1900), leaf(7)),
            1900.0,
            "same leaf: clock continues"
        );
        assert_eq!(watch.not_leader(), 0.0);
        assert_eq!(
            watch.observe(at(2000), leaf(9)),
            0.0,
            "another leaf: new streak"
        );
    }

    #[test]
    fn the_gauge_carries_the_last_published_age() {
        let recorder = CounterLog::default();
        let _local = metrics::set_default_local_recorder(&recorder);
        assert_eq!(
            recorder.gauge("journal_cleanup_detach_pending_seconds"),
            None
        );
        publish(0.0);
        publish(1801.0);
        assert_eq!(
            recorder.gauge("journal_cleanup_detach_pending_seconds"),
            Some(1801.0)
        );
        publish(0.0);
        assert_eq!(
            recorder.gauge("journal_cleanup_detach_pending_seconds"),
            Some(0.0)
        );
    }
}

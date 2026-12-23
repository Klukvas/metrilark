//! Complete accounting hours, proved from committed cycle snapshots (§8).
use super::{CyclePublication, Origin};
use chrono::{DateTime, Duration, Timelike as _, Utc};

/// The canonical conservative processed-until allowance, ADR-0001 §8.
/// It covers accepted_at before xid assignment (BEGIN + writer timeout + clock).
pub(crate) const REPLAY_HOURS: i64 = 24;

const ACCEPTANCE_ALLOWANCE: Duration = Duration::seconds(31);

#[derive(Clone, Copy, Debug)]
struct Fence {
    observed_at: DateTime<Utc>,
    xmax: u64,
}

#[derive(Debug, Default)]
pub(crate) struct Frontier {
    origin: Option<Origin>,
    observed_at: Option<DateTime<Utc>>,
    fence: Option<Fence>,
    complete_until: Option<DateTime<Utc>>,
    next_hour: Option<DateTime<Utc>>,
}

fn hour(at: DateTime<Utc>) -> DateTime<Utc> {
    at.with_minute(0)
        .and_then(|at| at.with_second(0))
        .and_then(|at| at.with_nanosecond(0))
        .expect("UTC hour")
}

impl Frontier {
    pub(crate) fn invalidates_delivery(&self, publication: CyclePublication) -> bool {
        self.origin != Some(publication.origin)
            || self
                .observed_at
                .is_some_and(|at| publication.observed_at < at)
    }

    /// True when origin, clock or expiry invalidated the scan cursor.
    pub(crate) fn observe(&mut self, publication: CyclePublication) -> bool {
        let reset = self.invalidates_delivery(publication);
        if reset {
            *self = Self::default();
        }
        self.origin = Some(publication.origin);
        self.observed_at = Some(publication.observed_at);
        let next = *self
            .next_hour
            .get_or_insert(hour(publication.observed_at) - Duration::hours(REPLAY_HOURS));
        // CP accepts only the last eight days. Advancing an expired live
        // backlog is explicit and bounded; one rejected old report cannot
        // permanently starve every supported hour behind it.
        let oldest = hour(publication.observed_at - Duration::days(8)) + Duration::hours(1);
        let expired = next < oldest;
        if expired {
            metrics::counter!("budget_sampler_quota_anomaly_expired_hours_total")
                .increment((oldest - next).num_hours() as u64);
            self.next_hour = Some(oldest);
            self.fence = None;
        }
        let next = self.next_hour.expect("pending hour");
        // Capture one oldest pending fence; replacing it every tick would starve
        // the proof behind a slow horizon. No synthetic zero-lag ring is used.
        if self.fence.is_none()
            && publication.observed_at - ACCEPTANCE_ALLOWANCE >= next + Duration::hours(1)
        {
            self.fence = Some(Fence {
                observed_at: publication.observed_at,
                xmax: publication.xmax,
            });
        }
        if let Some(fence) = self.fence
            && publication.horizon >= fence.xmax
            && !publication.truncated
        {
            // h >= X_fence proves all pre-fence xids finished. A completely
            // drained committed cycle has counted every journal row below h.
            self.complete_until = Some(hour(fence.observed_at - ACCEPTANCE_ALLOWANCE));
            self.fence = None;
        }
        reset || expired
    }
    pub(crate) fn ready(&self) -> Option<DateTime<Utc>> {
        self.next_hour.filter(|hour| {
            self.complete_until
                .is_some_and(|until| *hour + Duration::hours(1) <= until)
        })
    }
    pub(crate) fn finish(&mut self, hour: DateTime<Utc>) {
        if self.next_hour == Some(hour) {
            self.next_hour = Some(hour + Duration::hours(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone as _;
    use uuid::Uuid;
    fn publication(seconds: i64, horizon: u64, xmax: u64, truncated: bool) -> CyclePublication {
        CyclePublication {
            origin: Origin {
                dataset_id: Uuid::nil(),
                activation_id: Uuid::nil(),
                epoch: 1,
            },
            observed_at: Utc.timestamp_opt(1_800_000_000 + seconds, 0).unwrap(),
            horizon,
            xmax,
            truncated,
        }
    }
    #[test]
    fn fresh_restart_replays_twenty_four_closed_hours_without_inheriting_a_cursor() {
        let mut previous = Frontier::default();
        previous.observe(publication(31, 30, 30, false));
        let first = previous.ready().unwrap();
        previous.finish(first);
        let mut restarted = Frontier::default();
        restarted.observe(publication(2 * 3600 + 31, 40, 40, false));
        assert_eq!(restarted.ready(), Some(first + Duration::hours(2)));
        assert_eq!(
            restarted.ready().unwrap(),
            hour(publication(2 * 3600 + 31, 40, 40, false).observed_at)
                - Duration::hours(REPLAY_HOURS)
        );
    }

    #[test]
    fn closed_hour_waits_for_preassignment_allowance_horizon_and_fully_drained_commit() {
        // 1_800_000_000 is 08:00 UTC: the comparison hour is 07:00.
        let mut frontier = Frontier::default();
        frontier.observe(publication(0, 10, 20, false));
        frontier.next_hour = Some(publication(0, 0, 0, false).observed_at - Duration::hours(1));
        frontier.fence = None;
        for sample in [
            publication(0, 10, 20, false),
            publication(30, 20, 30, false),
            publication(31, 29, 30, false),
            publication(32, 30, 40, true),
        ] {
            frontier.observe(sample);
            assert!(
                frontier.ready().is_none(),
                "unproven partial counts cannot be evaluated: {sample:?}"
            );
        }
        frontier.observe(publication(33, 30, 41, false));
        let ready = frontier
            .ready()
            .expect("retained fence xmax30 reached and fully drained");
        assert_eq!(
            ready,
            publication(0, 0, 0, false).observed_at - Duration::hours(1)
        );
        frontier.finish(ready);
        assert!(frontier.ready().is_none());
    }
    #[test]
    fn delayed_accounting_neither_persists_partial_bot_mix_nor_loses_final_volume_spike() {
        use metrilark_metering::{AnomalyHour, AnomalyValue, quota_anomalies};
        let history = [AnomalyHour {
            billable: 7,
            bot: 2,
            accepted: 9,
            genuine_hour: true,
        }; 7];
        let mut frontier = Frontier::default();
        let mut reports = Vec::new();
        for (sample, billable) in [
            (publication(31, 10, 30, false), 49_999),
            (publication(32, 30, 40, true), 50_000),
            (publication(33, 40, 41, false), 50_001),
        ] {
            frontier.observe(sample);
            if let Some(hour) = frontier.ready() {
                reports.extend(quota_anomalies(
                    AnomalyHour {
                        billable,
                        bot: 100_000,
                        accepted: billable + 100_000,
                        genuine_hour: true,
                    },
                    &history,
                ));
                frontier.finish(hour);
            }
        }
        assert_eq!(
            reports.len(),
            1,
            "no irreversible false bot alert from partial mix"
        );
        assert_eq!(reports[0].kind, "billable_spike");
        assert_eq!(
            reports[0].value,
            AnomalyValue::Count(50_001),
            "final accounting is retried before marking the hour done"
        );
    }
    #[test]
    fn expired_pending_hours_advance_inside_the_cp_eight_day_horizon() {
        let mut frontier = Frontier::default();
        frontier.observe(publication(31, 10, 30, false));
        let recovery = publication(9 * 86400, 200, 200, false);
        assert!(frontier.observe(recovery), "expired retry cursor resets");
        assert!(frontier.ready().unwrap() > recovery.observed_at - Duration::days(8));
    }
    #[test]
    fn stalled_frontier_retains_old_pending_hour_and_epoch_or_clock_reset_revokes_proof() {
        let mut frontier = Frontier::default();
        frontier.observe(publication(31, 10, 30, false));
        frontier.observe(publication(3 * 3600, 29, 1000, false));
        assert!(frontier.ready().is_none());
        frontier.observe(publication(3 * 3600 + 1, 1000, 1001, false));
        let oldest = frontier.ready().unwrap();
        frontier.finish(oldest);
        frontier.observe(publication(3 * 3600 + 2, 1001, 1002, false));
        frontier.observe(publication(3 * 3600 + 3, 1002, 1003, false));
        assert_eq!(
            frontier.ready(),
            Some(oldest + Duration::hours(1)),
            "live process does not drop hours while waiting"
        );
        assert!(
            frontier.observe(publication(1, 10, 11, false)),
            "clock rollback resets proof"
        );
        assert!(frontier.ready().is_none());
        let mut next = publication(40, 100, 100, false);
        next.origin.epoch = 2;
        assert!(
            frontier.observe(next),
            "epoch invalidates pending report cursor"
        );
    }
}

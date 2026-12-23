//! Bounded, fair delivery of immutable anomaly keys across accounting hours.
use chrono::{DateTime, Duration as Span, Utc};
use metrilark_metering::QuotaAnomaly;
use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

const PENDING_LIMIT: usize = 16_384;
const KEY_BOUND: Duration = Duration::from_secs(1);

/// Outcome of one failed CP call for a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyFailure {
    /// The key stays queued for the next pass.
    Retry(&'static str),
    /// CP refused this immutable key for good; retrying it only spends the
    /// pass deadline of healthy keys. The key is dropped and counted.
    Rejected(&'static str),
}

#[derive(Clone, Copy, Debug)]
struct Pending {
    hour: DateTime<Utc>,
    project: Uuid,
    anomaly: QuotaAnomaly,
}

const HOUR_LIMIT: usize = 193;
#[derive(Debug, Default)]
struct HourProgress {
    reported: u64,
    scanned: bool,
    emitted: Option<u64>,
}

#[derive(Debug, Default)]
pub(crate) struct Delivery {
    pending: VecDeque<Pending>,
    hours: BTreeMap<DateTime<Utc>, HourProgress>,
}

impl Delivery {
    /// The page drains only what fits; a full queue preserves its unqueued suffix.
    pub(crate) fn stage(&mut self, hour: DateTime<Utc>, reports: &mut Vec<(Uuid, QuotaAnomaly)>) {
        if !self.hours.contains_key(&hour) && self.hours.len() == HOUR_LIMIT {
            return;
        }
        self.hours.entry(hour).or_default();
        let count = reports.len().min(PENDING_LIMIT - self.pending.len());
        self.pending
            .extend(reports.drain(..count).map(|(project, anomaly)| Pending {
                hour,
                project,
                anomaly,
            }));
    }

    pub(crate) fn expire(&mut self, observed_at: DateTime<Utc>) {
        let before = self.pending.len();
        self.pending
            .retain(|pending| pending.hour > observed_at - Span::days(8));
        self.hours
            .retain(|hour, _| *hour > observed_at - Span::days(8));
        metrics::counter!("budget_sampler_quota_anomaly_expired_keys_total")
            .increment((before - self.pending.len()) as u64);
    }

    pub(crate) fn finish(&mut self, hour: DateTime<Utc>) {
        if let Some(progress) = self.hours.get_mut(&hour) {
            progress.scanned = true;
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub(crate) fn scanned_for_test(&self, hour: DateTime<Utc>) -> bool {
        self.hours
            .get(&hour)
            .is_some_and(|progress| progress.scanned)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub(crate) fn queued_for_test(&self, hour: DateTime<Utc>, projects: &[Uuid]) -> Vec<usize> {
        projects
            .iter()
            .map(|project| {
                self.pending
                    .iter()
                    .filter(|pending| pending.hour == hour && pending.project == *project)
                    .count()
            })
            .collect()
    }

    /// Emit the cumulative hour total at scan completion and after late
    /// confirmations. Counters are bounded by the same eight-day CP horizon.
    pub(crate) fn take_checked(&mut self) -> Vec<super::SamplerEvent> {
        self.hours
            .values_mut()
            .filter_map(|progress| {
                if !progress.scanned || progress.emitted == Some(progress.reported) {
                    return None;
                }
                progress.emitted = Some(progress.reported);
                Some(super::SamplerEvent::QuotaAnomalyChecked {
                    reported: progress.reported,
                })
            })
            .collect()
    }

    pub(crate) async fn send<F, Fut>(
        &mut self,
        bound: Duration,
        mut send: F,
    ) -> Result<u64, &'static str>
    where
        F: FnMut(DateTime<Utc>, Uuid, QuotaAnomaly) -> Fut,
        Fut: Future<Output = Result<(), KeyFailure>>,
    {
        let deadline = Instant::now() + bound;
        let mut reported = 0;
        let mut failure = None;
        // Each key gets at most one attempt per pass. Rotation after failures
        // gives healthy keys the next pass even when a deadline cuts this pass.
        for _ in 0..self.pending.len() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                failure = Some("timeout");
                break;
            }
            let pending = *self.pending.front().expect("remaining key");
            let outcome = tokio::time::timeout(
                remaining.min(KEY_BOUND),
                send(pending.hour, pending.project, pending.anomaly),
            )
            .await;
            // Keep the front in memory across await: cancellation or an unknown
            // outcome can never silently lose its immutable idempotency payload.
            let pending = self.pending.pop_front().expect("attempted key");
            match outcome {
                Ok(Ok(())) => {
                    reported += 1;
                    self.hours
                        .get_mut(&pending.hour)
                        .expect("tracked key hour")
                        .reported += 1;
                    // Delivered, not stored: CP keeps the first copy of a
                    // retried key (ON CONFLICT DO NOTHING) and still succeeds.
                    metrics::counter!("budget_sampler_quota_anomalies_delivered_total")
                        .increment(1);
                }
                Ok(Err(KeyFailure::Rejected(reason))) => {
                    metrics::counter!("budget_sampler_quota_anomaly_rejected_keys_total", "reason" => reason)
                        .increment(1);
                }
                other => {
                    failure = Some(match other {
                        Ok(Err(KeyFailure::Retry(reason))) => reason,
                        _ => "timeout",
                    });
                    self.pending.push_back(pending);
                }
            }
        }
        failure.map_or(Ok(reported), Err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone as _;
    use metrilark_metering::AnomalyValue;
    fn reports(count: u128) -> Vec<(Uuid, QuotaAnomaly)> {
        (1..=count)
            .map(|id| {
                (
                    Uuid::from_u128(id),
                    QuotaAnomaly {
                        kind: "billable_spike",
                        value: AnomalyValue::Count(50_001),
                    },
                )
            })
            .collect()
    }
    #[test]
    fn fixture_progress_distinguishes_hours_projects_and_later_pages() {
        let hour = Utc.timestamp_opt(1_800_000_000, 0).unwrap();
        let later = hour + Span::hours(1);
        let projects = [Uuid::from_u128(1), Uuid::from_u128(2)];
        let mut delivery = Delivery::default();
        delivery.stage(hour, &mut reports(1));
        delivery.stage(later, &mut reports(2));
        delivery.finish(later);
        assert!(!delivery.scanned_for_test(hour));
        assert!(delivery.scanned_for_test(later));
        assert_eq!(delivery.queued_for_test(hour, &projects), vec![1, 0]);
        delivery.stage(hour, &mut vec![reports(2)[1], reports(2)[1]]);
        delivery.finish(hour);
        assert!(delivery.scanned_for_test(hour));
        assert_eq!(delivery.queued_for_test(hour, &projects), vec![1, 2]);
    }

    #[tokio::test(start_paused = true)]
    async fn failed_and_slow_keys_do_not_block_healthy_keys_or_lose_confirmations() {
        let hour = Utc.timestamp_opt(1_800_000_000, 0).unwrap();
        let mut delivery = Delivery::default();
        delivery.stage(hour, &mut reports(30));
        let start = Instant::now();
        let mut received = Vec::new();
        assert_eq!(
            delivery
                .send(Duration::from_secs(2), |_, project, _| {
                    received.push(project);
                    async move {
                        if project == Uuid::from_u128(1) {
                            std::future::pending().await
                        } else {
                            Ok(())
                        }
                    }
                })
                .await,
            Err("timeout")
        );
        assert!(start.elapsed() <= Duration::from_secs(2));
        assert_eq!(received.len(), 30);
        assert_eq!(delivery.pending.len(), 1);
        let later = hour + Span::hours(1);
        delivery.stage(later, &mut vec![(Uuid::from_u128(31), reports(1)[0].1)]);
        let mut confirmed = Vec::new();
        assert_eq!(
            delivery
                .send(Duration::from_secs(2), |at, project, anomaly| {
                    confirmed.push((at, project, anomaly.value));
                    std::future::ready(Ok(()))
                })
                .await,
            Ok(2)
        );
        assert_eq!(
            confirmed,
            vec![
                (hour, Uuid::from_u128(1), AnomalyValue::Count(50_001)),
                (later, Uuid::from_u128(31), AnomalyValue::Count(50_001))
            ]
        );
        assert!(delivery.pending.is_empty());
    }
    #[tokio::test(start_paused = true)]
    async fn rejected_keys_are_dropped_once_without_failing_the_pass() {
        let hour = Utc.timestamp_opt(1_800_000_000, 0).unwrap();
        let mut delivery = Delivery::default();
        delivery.stage(hour, &mut reports(3));
        delivery.finish(hour);
        let mut attempts = Vec::new();
        assert_eq!(
            delivery
                .send(Duration::from_secs(2), |_, project, _| {
                    attempts.push(project);
                    std::future::ready(match project.as_u128() {
                        1 => Err(KeyFailure::Rejected("project_missing")),
                        2 => Err(KeyFailure::Rejected("hour_out_of_range")),
                        _ => Ok(()),
                    })
                })
                .await,
            Ok(1),
            "terminal refusals are counted, not reported as a failed pass"
        );
        assert_eq!(attempts.len(), 3);
        assert!(delivery.pending.is_empty(), "nothing is retried next tick");
        assert_eq!(
            delivery.take_checked(),
            vec![super::super::SamplerEvent::QuotaAnomalyChecked { reported: 1 }]
        );
        assert_eq!(
            delivery
                .send(Duration::from_secs(2), |_, _, _| std::future::ready(Err(
                    KeyFailure::Retry("unexpected_send")
                )))
                .await,
            Ok(0)
        );
    }
    #[tokio::test(start_paused = true)]
    async fn ordinary_slow_successes_keep_cumulative_hour_totals_across_pages() {
        let hour = Utc.timestamp_opt(1_800_000_000, 0).unwrap();
        let mut delivery = Delivery::default();
        delivery.stage(hour, &mut reports(1));
        assert_eq!(
            delivery
                .send(Duration::from_secs(2), |_, _, _| async {
                    tokio::time::sleep(Duration::from_millis(700)).await;
                    Ok(())
                })
                .await,
            Ok(1)
        );
        assert!(
            delivery.take_checked().is_empty(),
            "full scan not yet complete"
        );
        delivery.stage(hour, &mut vec![(Uuid::from_u128(2), reports(1)[0].1)]);
        delivery.finish(hour);
        assert_eq!(
            delivery
                .send(Duration::from_secs(2), |_, _, _| std::future::ready(Ok(())))
                .await,
            Ok(1)
        );
        assert_eq!(
            delivery.take_checked(),
            vec![super::super::SamplerEvent::QuotaAnomalyChecked { reported: 2 }]
        );
        assert!(delivery.take_checked().is_empty());
        assert_eq!(
            delivery
                .send(Duration::from_secs(2), |_, _, _| std::future::ready(Err(
                    KeyFailure::Retry("unexpected_send")
                )))
                .await,
            Ok(0)
        );
    }
    #[tokio::test(start_paused = true)]
    async fn total_deadline_rotates_unattempted_suffix_and_queue_is_capped_and_expires() {
        let hour = Utc.timestamp_opt(1_800_000_000, 0).unwrap();
        let mut delivery = Delivery::default();
        let mut page = reports(PENDING_LIMIT as u128 + 1);
        delivery.stage(hour, &mut page);
        assert_eq!(page.len(), 1);
        let mut attempted = Vec::new();
        let start = Instant::now();
        assert_eq!(
            delivery
                .send(Duration::from_secs(2), |_, project, _| {
                    attempted.push(project);
                    std::future::pending::<Result<(), KeyFailure>>()
                })
                .await,
            Err("timeout")
        );
        assert_eq!(start.elapsed(), Duration::from_secs(2));
        let last = *attempted.last().unwrap();
        assert!(last < Uuid::from_u128(PENDING_LIMIT as u128));
        assert_eq!(
            delivery.pending.front().unwrap().project,
            Uuid::from_u128(last.as_u128() + 1)
        );
        delivery.expire(hour + Span::days(8));
        assert!(delivery.pending.is_empty());
        delivery.stage(hour + Span::days(8), &mut page);
        assert!(page.is_empty());
    }
}

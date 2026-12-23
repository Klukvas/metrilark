//! Closed UTC-hour detector. Seed rows do not establish an hourly baseline.
use super::anomaly_delivery::KeyFailure;
use super::anomaly_walk::Organizations;
use super::error::ReportingError;
use super::{SamplerError, SamplerEvent};
use chrono::{DateTime, Duration, Utc};
use metrilark_metering::{AnomalyHour, quota_anomalies};
use sqlx::PgConnection;
use sqlx::PgPool;
use sqlx::Row as _;
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Debug, Default)]
pub(crate) struct Detector {
    frontier: super::anomaly_frontier::Frontier,
    delivery: super::anomaly_delivery::Delivery,
    pending: Option<Page>,
    after: Option<Uuid>,
    events: Vec<SamplerEvent>,
    page_size: super::adaptive::Size<64>,
}

#[derive(Debug)]
struct Page {
    hour: DateTime<Utc>,
    scanned: usize,
    reports: Vec<(Uuid, metrilark_metering::QuotaAnomaly)>,
    last: Option<Uuid>,
    complete: bool,
    /// The walk ran out of its budget: the next page is halved.
    out_of_budget: bool,
    skipped: Vec<SamplerEvent>,
}

/// Bound of one delivery pass over queued keys.
pub(super) const DELIVERY_BOUND: std::time::Duration = std::time::Duration::from_secs(2);

impl Detector {
    pub(crate) fn observe(&mut self, publication: super::CyclePublication) {
        let reset_delivery = self.frontier.invalidates_delivery(publication);
        self.delivery.expire(publication.observed_at);
        if reset_delivery {
            self.delivery = super::anomaly_delivery::Delivery::default();
        }
        if self.frontier.observe(publication) {
            self.pending = None;
            self.after = None;
        }
    }

    /// Delivers queued keys and, when `scan` is set, reads the next page.
    pub(crate) async fn run(
        &mut self,
        connection: &mut PgConnection,
        pool: &PgPool,
        scan: bool,
    ) -> Result<Vec<SamplerEvent>, SamplerError> {
        let result = self.check(connection, pool, scan).await;
        let mut events = std::mem::take(&mut self.events);
        events.extend(self.delivery.take_checked());
        events.extend(Self::checked(result)?);
        Ok(events)
    }

    #[cfg(feature = "test-hooks")]
    pub(crate) fn scanned_for_test(&self, hour: DateTime<Utc>) -> bool {
        self.delivery.scanned_for_test(hour)
    }

    #[cfg(feature = "test-hooks")]
    pub(crate) fn queued_for_test(&self, hour: DateTime<Utc>, projects: &[Uuid]) -> Vec<usize> {
        self.delivery.queued_for_test(hour, projects)
    }

    pub(crate) fn checked(
        result: Result<Option<u64>, ReportingError>,
    ) -> Result<Vec<SamplerEvent>, SamplerError> {
        match result {
            Ok(Some(reported)) => Ok(vec![SamplerEvent::QuotaAnomalyChecked { reported }]),
            Ok(None) => Ok(Vec::new()),
            Err(error) => {
                let reason = error.reason()?;
                metrics::counter!("budget_sampler_quota_anomaly_failures_total","reason"=>reason)
                    .increment(1);
                Ok(vec![SamplerEvent::QuotaAnomalyFailed { reason }])
            }
        }
    }

    async fn check(
        &mut self,
        connection: &mut PgConnection,
        pool: &PgPool,
        scan: bool,
    ) -> Result<Option<u64>, ReportingError> {
        let page = if scan && let Some(hour) = self.frontier.ready() {
            if self.pending.as_ref().is_none_or(|page| page.hour != hour) {
                Self::page(connection, hour, self.after, self.page_size.get())
                    .await
                    .map(Some)
            } else {
                Ok(None)
            }
        } else {
            Ok(None)
        };
        self.finish_check(page, |hour, project, anomaly| async move {
            let (numerator, denominator) = anomaly.value.ratio();
            sqlx::query("SELECT public.quota_anomaly_report($1,$2,$3,trim_scale($4::bigint::numeric / $5::bigint::numeric))")
                .bind(project).bind(hour).bind(anomaly.kind).bind(numerator).bind(denominator)
                .execute(pool).await.map_err(|error| key_failure(&error, hour, Utc::now()))?;
            Ok(())
        }).await
    }

    async fn finish_check<F, Fut>(
        &mut self,
        page: Result<Option<Page>, ReportingError>,
        send: F,
    ) -> Result<Option<u64>, ReportingError>
    where
        F: FnMut(DateTime<Utc>, Uuid, metrilark_metering::QuotaAnomaly) -> Fut,
        Fut: std::future::Future<Output = Result<(), KeyFailure>>,
    {
        let scan = match page {
            Ok(page) => {
                if let Some(page) = page {
                    if page.out_of_budget {
                        self.page_size.timeout();
                    } else {
                        self.page_size.success(page.scanned);
                    }
                    self.pending = Some(page);
                }
                if self.pending.is_some() {
                    self.stage_pending();
                }
                Ok(())
            }
            // An unknown journal stream may have lost the session leadership
            // lock. Stop before any CP write, including previously queued keys.
            Err(error @ ReportingError::FatalJournal(_)) => return Err(error),
            Err(error) => {
                if matches!(&error, ReportingError::BestEffort("timeout")) {
                    self.page_size.timeout();
                }
                Err(error)
            }
        };
        // Retry keys independently of the scan frontier, including when every
        // currently proven hour has already been scanned.
        let delivered = self.delivery.send(DELIVERY_BOUND, send).await;
        scan?;
        delivered.map_err(ReportingError::from)?;
        Ok(None)
    }

    fn stage_pending(&mut self) {
        let page = self.pending.as_mut().expect("calculated immutable page");
        self.events.append(&mut page.skipped);
        self.delivery.stage(page.hour, &mut page.reports);
        if page.reports.is_empty() {
            let page = self.pending.take().expect("queued page");
            if page.complete {
                self.frontier.finish(page.hour);
                self.after = None;
                self.delivery.finish(page.hour);
            } else {
                self.after = page.last;
            }
        }
    }

    async fn page(
        connection: &mut PgConnection,
        hour: DateTime<Utc>,
        after: Option<Uuid>,
        size: usize,
    ) -> Result<Page, ReportingError> {
        let deadline = tokio::time::Instant::now() + super::anomaly_walk::SCAN_BOUND;
        let super::anomaly_walk::Walked {
            organizations,
            complete,
            out_of_budget,
        } = super::anomaly_walk::walk(&mut *connection, after, size, deadline).await?;
        let last = organizations.last().copied();
        let hours: Vec<_> = (0..=7).map(|day| hour - Duration::days(day)).collect();
        // quota_usage_pkey constrains both reads by organization, and the
        // existence probe also by project. Its trailing hour predicates filter
        // those ranges; no hour-leading index or global hour scan is assumed.
        // One LIMIT 1 probe per project establishes raw evidence older than all
        // eight samples, even when that sentinel is outside the eight-day range.
        let rows=sqlx::query("WITH genuine AS MATERIALIZED (SELECT q.organization_id,q.project_id,q.hour_utc FROM journal.quota_usage q WHERE q.organization_id=ANY($1::uuid[]) AND q.hour_utc=ANY($2::timestamptz[]) GROUP BY q.organization_id,q.project_id,q.hour_utc HAVING bool_or(q.env_kind=1) AND NOT bool_or(q.seeded)), hours AS MATERIALIZED (SELECT q.organization_id,q.project_id,q.hour_utc,coalesce(sum(q.count) FILTER (WHERE q.env_kind=1 AND q.bill_class=1),0)::text AS billable,coalesce(sum(q.count) FILTER (WHERE q.env_kind=1 AND q.bill_class IN (1,2)),0)::text AS accepted,coalesce(sum(q.count) FILTER (WHERE q.env_kind=1 AND q.bill_class=2),0)::text AS bot FROM genuine JOIN journal.quota_usage q USING(organization_id,project_id,hour_utc) GROUP BY q.organization_id,q.project_id,q.hour_utc), raw_projects AS MATERIALIZED (SELECT p.organization_id,p.project_id,g.seeded_epoch IS NULL OR EXISTS (SELECT 1 FROM journal.quota_usage earlier WHERE earlier.organization_id=p.organization_id AND earlier.project_id=p.project_id AND NOT earlier.seeded AND earlier.hour_utc<$3::timestamptz LIMIT 1) AS established FROM (SELECT DISTINCT organization_id,project_id FROM hours) p CROSS JOIN journal.budget_snapshot g WHERE g.scope='global') SELECT h.project_id,h.hour_utc,h.billable,h.accepted,h.bot,NOT p.established FROM hours h JOIN raw_projects p USING(organization_id,project_id) ORDER BY h.project_id,h.hour_utc")
            .bind(&organizations).bind(&hours).bind(hour - Duration::days(7)).fetch_all(connection).await.map_err(|error|read_error("quota_anomaly_snapshot",error))?;
        // Production must exist in the hour, while seed provenance covers all
        // environments: a seeded staging cell also excludes a mixed hour.
        // Seed upserts never clear provenance. Missing days remain missing;
        // neither folded totals nor a partial first activation hour is raw.
        let mut projects: BTreeMap<Uuid, BTreeMap<DateTime<Utc>, AnomalyHour>> = BTreeMap::new();
        let mut skipped = Vec::new();
        for row in rows {
            let project = row.try_get(0).map_err(|_| "snapshot")?;
            let at = row.try_get(1).map_err(|_| "snapshot")?;
            let counts: [String; 3] = [
                row.try_get(2).map_err(|_| "snapshot")?,
                row.try_get(3).map_err(|_| "snapshot")?,
                row.try_get(4).map_err(|_| "snapshot")?,
            ];
            let Some(mut sample) = checked_hour(&counts)? else {
                skipped.push(SamplerEvent::QuotaAnomalyGroupSkipped { reason: "overflow" });
                continue;
            };
            sample.genuine_hour = !row.try_get::<bool, _>(5).map_err(|_| "snapshot")?;
            projects.entry(project).or_default().insert(at, sample);
        }
        let mut reports = Vec::new();
        for (project, hours) in projects {
            let Some(current) = hours.get(&hour).copied() else {
                continue;
            };
            // Missing days remain missing, never a fabricated zero sample.
            let history: Vec<_> = (1..=7)
                .filter_map(|day| hours.get(&(hour - Duration::days(day))).copied())
                .collect();
            reports.extend(
                quota_anomalies(current, &history)
                    .into_iter()
                    .map(|anomaly| (project, anomaly)),
            );
        }
        Ok(Page {
            hour,
            scanned: organizations.len(),
            last,
            complete,
            out_of_budget,
            reports,
            skipped,
        })
    }
}

/// `quota_anomaly_report` refusals that no retry of the same immutable key can
/// change: the project is gone (23503), or the hour is outside CP's eight-day
/// window (22023). A fresh hour can also be 22023 while the CP clock lags the
/// journal clock, so only hours well past that skew are dropped.
fn key_failure(error: &sqlx::Error, hour: DateTime<Utc>, now: DateTime<Utc>) -> KeyFailure {
    match super::error::sqlstate(error).as_deref() {
        Some("23503") => KeyFailure::Rejected("project_missing"),
        Some("22023") if hour + Duration::hours(2) <= now => {
            KeyFailure::Rejected("hour_out_of_range")
        }
        _ => KeyFailure::Retry("database"),
    }
}

fn read_error(step: &'static str, error: sqlx::Error) -> ReportingError {
    if super::error::sqlstate(&error).as_deref() == Some("57014") {
        ReportingError::from("timeout")
    } else {
        ReportingError::journal(step, error)
    }
}

impl Organizations for PgConnection {
    async fn after(&mut self, previous: Option<Uuid>) -> Result<Option<Uuid>, ReportingError> {
        // A loose index walk seeks past each organization's entire history.
        // DISTINCT + LIMIT could still visit every historical row of 64 orgs.
        let row = match previous {
            Some(previous) => sqlx::query("SELECT organization_id FROM journal.quota_usage WHERE organization_id > $1 ORDER BY organization_id LIMIT 1")
                .bind(previous).fetch_optional(&mut *self).await,
            None => sqlx::query("SELECT organization_id FROM journal.quota_usage ORDER BY organization_id LIMIT 1")
                .fetch_optional(&mut *self).await,
        }.map_err(|error| read_error("quota_anomaly_organizations", error))?;
        row.map(|row| row.try_get(0))
            .transpose()
            .map_err(|_| ReportingError::from("snapshot"))
    }
}

// PostgreSQL SUM(bigint) stays numeric until this per-group checked conversion.
// A single oversized group must not turn the whole organization page into 22003.
fn checked_hour(counts: &[String; 3]) -> Result<Option<AnomalyHour>, &'static str> {
    let mut parsed = [0; 3];
    for (target, count) in parsed.iter_mut().zip(counts) {
        match count.parse::<i64>() {
            Ok(value) => *target = value,
            Err(error)
                if matches!(
                    error.kind(),
                    std::num::IntErrorKind::PosOverflow | std::num::IntErrorKind::NegOverflow
                ) =>
            {
                return Ok(None);
            }
            Err(_) => return Err("snapshot"),
        }
    }
    Ok(Some(AnomalyHour {
        billable: parsed[0],
        accepted: parsed[1],
        bot: parsed[2],
        genuine_hour: true,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone as _;
    use metrilark_metering::{AnomalyValue, QuotaAnomaly};
    fn publication(seconds: i64) -> super::super::CyclePublication {
        super::super::CyclePublication {
            origin: super::super::Origin {
                dataset_id: Uuid::nil(),
                activation_id: Uuid::nil(),
                epoch: 1,
            },
            observed_at: Utc.timestamp_opt(1_800_000_000 + seconds, 0).unwrap(),
            horizon: 30,
            xmax: 30,
            truncated: false,
        }
    }
    fn report() -> (Uuid, metrilark_metering::QuotaAnomaly) {
        (
            Uuid::from_u128(1),
            QuotaAnomaly {
                kind: "billable_spike",
                value: AnomalyValue::Count(50_001),
            },
        )
    }
    #[tokio::test]
    async fn fatal_journal_scan_never_sends_previously_queued_reports() {
        for error in super::super::error::tests::reporting_transport_errors() {
            let mut detector = Detector::default();
            detector.observe(publication(31));
            let hour = detector.frontier.ready().unwrap();
            detector.delivery.stage(hour, &mut vec![report()]);
            detector.delivery.finish(hour);
            let mut sent = 0;
            let result = detector
                .finish_check(Err(error), |_, _, _| {
                    sent += 1;
                    std::future::ready(Ok(()))
                })
                .await;
            assert!(
                result
                    .unwrap_err()
                    .reason()
                    .unwrap_err()
                    .discards_connection()
            );
            assert_eq!(sent, 0, "fatal journal errors stop every CP write");
            assert_eq!(detector.page_size.get(), 64);
        }
    }

    #[tokio::test]
    async fn scan_timeout_still_retries_ready_keys_and_halves_the_next_read() {
        let mut detector = Detector::default();
        detector.observe(publication(31));
        let hour = detector.frontier.ready().unwrap();
        detector.delivery.stage(hour, &mut vec![report()]);
        detector.delivery.finish(hour);
        let mut sent = 0;
        let timeout = read_error(
            "quota_anomaly_snapshot",
            super::super::error::tests::query_timeout(),
        );
        let result = detector
            .finish_check(Err(timeout), |at, _, _| {
                assert_eq!(at, hour);
                sent += 1;
                std::future::ready(Ok(()))
            })
            .await;
        assert_eq!(result.unwrap_err().reason().unwrap(), "timeout");
        assert_eq!(sent, 1);
        assert_eq!(detector.page_size.get(), 32);
        assert_eq!(
            detector.delivery.take_checked(),
            vec![SamplerEvent::QuotaAnomalyChecked { reported: 1 }]
        );
        detector
            .finish_check(
                Ok(Some(Page {
                    hour,
                    scanned: 32,
                    reports: vec![],
                    last: Some(Uuid::from_u128(32)),
                    complete: false,
                    out_of_budget: false,
                    skipped: vec![],
                })),
                |_, _, _| std::future::ready(Ok(())),
            )
            .await
            .unwrap();
        assert_eq!(detector.after, Some(Uuid::from_u128(32)));
        assert_eq!(detector.page_size.get(), 64);
    }

    #[tokio::test]
    async fn page_cut_by_the_budget_is_staged_and_halves_the_next_page() {
        let mut detector = Detector::default();
        detector.observe(publication(31));
        let hour = detector.frontier.ready().unwrap();
        detector
            .finish_check(
                Ok(Some(Page {
                    hour,
                    scanned: 5,
                    reports: vec![],
                    last: Some(Uuid::from_u128(5)),
                    complete: false,
                    out_of_budget: true,
                    skipped: vec![],
                })),
                |_, _, _| std::future::ready(Ok(())),
            )
            .await
            .unwrap();
        assert_eq!(detector.after, Some(Uuid::from_u128(5)), "cursor advances");
        assert_eq!(detector.page_size.get(), 32);
        assert_eq!(detector.frontier.ready(), Some(hour), "hour stays open");
    }

    #[tokio::test]
    async fn failed_key_does_not_hold_page_or_hour_and_late_success_is_counted() {
        let mut detector = Detector::default();
        detector.observe(publication(31));
        let hour = detector.frontier.ready().unwrap();
        detector.pending = Some(Page {
            hour,
            scanned: 64,
            reports: vec![report()],
            last: Some(Uuid::from_u128(64)),
            complete: false,
            out_of_budget: false,
            skipped: vec![],
        });
        detector.stage_pending();
        assert_eq!(detector.after, Some(Uuid::from_u128(64)));
        assert_eq!(
            detector
                .delivery
                .send(std::time::Duration::from_secs(2), |_, _, _| {
                    std::future::ready(Err(KeyFailure::Retry("database")))
                })
                .await,
            Err("database")
        );
        assert_eq!(detector.frontier.ready(), Some(hour));
        detector.pending = Some(Page {
            hour,
            scanned: 64,
            reports: vec![],
            last: None,
            complete: true,
            out_of_budget: false,
            skipped: vec![],
        });
        detector.stage_pending();
        assert_eq!(detector.frontier.ready(), Some(hour + Duration::hours(1)));
        assert_eq!(
            detector.delivery.take_checked(),
            vec![SamplerEvent::QuotaAnomalyChecked { reported: 0 }]
        );
        assert_eq!(
            detector
                .delivery
                .send(std::time::Duration::from_secs(2), |at, _, value| {
                    assert_eq!(at, hour);
                    assert_eq!(value, report().1);
                    std::future::ready(Ok(()))
                })
                .await,
            Ok(1)
        );
        assert_eq!(
            detector.delivery.take_checked(),
            vec![SamplerEvent::QuotaAnomalyChecked { reported: 1 }]
        );
    }
    #[tokio::test]
    async fn scan_expiry_preserves_supported_delivery_but_origin_reset_discards_it() {
        let mut detector = Detector::default();
        let initial = publication(31);
        detector.observe(initial);
        let recent = initial.observed_at - Duration::hours(1);
        detector.delivery.stage(recent, &mut vec![report()]);
        // The scan still waits at -24h; after seven days its cursor expires,
        // while the independently queued recent key remains inside eight days.
        detector.observe(publication(7 * 86400 + 31));
        let mut received = Vec::new();
        assert_eq!(
            detector
                .delivery
                .send(std::time::Duration::from_secs(2), |at, _, _| {
                    received.push(at);
                    std::future::ready(Ok(()))
                })
                .await,
            Ok(1)
        );
        assert_eq!(received, vec![recent]);
        detector.delivery.stage(recent, &mut vec![report()]);
        let mut changed = publication(7 * 86400 + 32);
        changed.origin.epoch = 2;
        detector.observe(changed);
        assert_eq!(
            detector
                .delivery
                .send(std::time::Duration::from_secs(2), |_, _, _| {
                    std::future::ready(Err(KeyFailure::Retry("unexpected_send")))
                })
                .await,
            Ok(0)
        );
    }
    #[test]
    fn deleted_projects_and_expired_hours_are_terminal_but_a_fresh_hour_is_retried() {
        use super::super::error::tests::server_reply;
        let hour = Utc.timestamp_opt(1_800_000_000, 0).unwrap();
        let later = hour + Duration::hours(2);
        assert_eq!(
            key_failure(&server_reply("23503"), hour, hour + Duration::hours(1)),
            KeyFailure::Rejected("project_missing")
        );
        assert_eq!(
            key_failure(&server_reply("22023"), hour, later),
            KeyFailure::Rejected("hour_out_of_range")
        );
        assert_eq!(
            key_failure(&server_reply("22023"), hour, later - Duration::seconds(1)),
            KeyFailure::Retry("database"),
            "CP clock skew on a just-closed hour heals by itself"
        );
        for retried in [
            server_reply("57014"),
            server_reply("40001"),
            server_reply("42501"),
        ] {
            assert_eq!(
                key_failure(&retried, hour, later),
                KeyFailure::Retry("database")
            );
        }
    }

    #[test]
    fn group_sum_is_exact_and_only_range_overflow_is_skipped() {
        let counts = [i64::MAX.to_string(), i64::MAX.to_string(), "0".into()];
        assert_eq!(checked_hour(&counts).unwrap().unwrap().billable, i64::MAX);
        let overflow = ["9223372036854775808".into(), "1".into(), "0".into()];
        assert_eq!(checked_hour(&overflow), Ok(None));
        let malformed = ["bad".into(), "1".into(), "0".into()];
        assert_eq!(checked_hour(&malformed), Err("snapshot"));
        assert!(
            checked_hour(&counts).unwrap().is_some(),
            "another group remains usable"
        );
    }
}

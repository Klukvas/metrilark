//! Best-effort CP publication; journal COMMIT always precedes this path.
//!
//! A missed at-boundary flush accepts loss of one <=30s interval. Attempts are
//! not window-aligned: one missed final pre-boundary call can leave nearly 60s
//! since the last success, and sustained failures can leave more. Closed windows
//! are never resent; CP accepts the previous window only for an in-flight call.
//! Ledger is financial truth and the source of the two-windows-above-100% rule.
use super::error::ReportingError;
use super::mirror_rows::{self, Batch, Organization};
use super::{QuotaWindow, SamplerError, SamplerEvent};
use crate::SourceClass;
use chrono::{DateTime, Utc};
use metrilark_metering::QuotaLimits;
use sqlx::PgConnection;
use sqlx::PgPool;
use sqlx::Row as _;
use sqlx::postgres::PgRow;
use std::collections::{BTreeMap, HashMap};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

mod delivery;

const EVERY: Duration = Duration::from_secs(30);
pub(super) const CP_BOUND: Duration = Duration::from_secs(2);
// Fixed-size (organization, window, hash) entries, independent of project count.
// 16K bounds this optimization to roughly 1-2 MiB, rather than retaining payloads.
const MAX_CONFIRMED: usize = 16_384;
type Key = (Uuid, DateTime<Utc>);

#[derive(Debug, Default)]
pub(crate) struct Mirror {
    attempted: Option<Instant>,
    confirmed: HashMap<Key, u64>,
    epoch: Option<i32>,
    offset: usize,
    rejected_report: Option<Instant>,
    plan_size: super::adaptive::Size<128>,
}

impl Mirror {
    pub(crate) fn observe(&mut self, publication: super::CyclePublication) {
        self.record_epoch(Some(publication.origin.epoch));
    }

    /// Publication runs at most once per `EVERY`.
    pub(crate) fn due(&self, now: Instant) -> bool {
        self.attempted
            .is_none_or(|at| now.saturating_duration_since(at) >= EVERY)
    }

    pub(crate) async fn publish(
        &mut self,
        connection: &mut PgConnection,
        pool: &PgPool,
        instance: &str,
        windows: &[QuotaWindow],
        skipped: u64,
        force: bool,
    ) -> Result<Vec<SamplerEvent>, SamplerError> {
        let now = Instant::now();
        if !force && !self.due(now) {
            return Ok(Vec::new());
        }
        self.attempted = Some(now);
        let (rows, overflow) = match mirror_rows::snapshot(connection, windows).await {
            Ok(rows) => rows,
            Err(error) => {
                self.failed();
                return Ok(Self::failure(
                    ReportingError::journal("quota_mirror_snapshot", error).reason()?,
                ));
            }
        };
        if let Some(epoch) = rows.first().map(|row| row.state.seeded_epoch) {
            self.record_epoch(Some(epoch));
        }
        if overflow > 0 {
            metrics::counter!("budget_sampler_quota_mirror_skipped_total", "reason" => "overflow")
                .increment(overflow);
            self.report_rejected("organization_overflow");
        }
        let missing = (windows.len() - rows.len()) as u64 - overflow;
        metrics::counter!("budget_sampler_quota_mirror_skipped_total", "reason" => "snapshot_unavailable")
            .increment(missing);
        metrics::counter!("budget_sampler_quota_mirror_skipped_total", "reason" => "window_unavailable")
            .increment(skipped);
        let rows = self.rotate_snapshot(rows);
        let trusted_high = AtomicU64::new(0);
        let result = tokio::time::timeout(CP_BOUND, async {
            let send = |batch| async move {
                send(pool, instance, batch).await.map_err(|error| {
                    if invalid_org(&error) {
                        delivery::SendError::Rejected
                    } else {
                        delivery::SendError::Database
                    }
                })
            };
            self.resolve_and_deliver(
                rows,
                skipped + missing + overflow,
                |chunk| resolve(pool, chunk, &trusted_high),
                send,
            )
            .await
        })
        .await;
        match result {
            Ok(Ok(skipped)) => {
                // Only a complete pass states the count; a failed one keeps the
                // last value, and `failed()` zeroes it.
                metrics::gauge!("ingest_organizations_trusted_server_share_high")
                    .set(trusted_high.load(Ordering::Relaxed) as f64);
                Ok(vec![SamplerEvent::QuotaMirrorFlushed { skipped }])
            }
            Ok(Err(reason)) => Ok(Self::failure(reason)),
            Err(_) => Ok(Self::failure("timeout")),
        }
    }

    fn rotate_snapshot(&mut self, mut rows: Vec<Organization>) -> Vec<Organization> {
        // Positions belong to the full publication, not its fluctuating dirty
        // subset. Advance before plan resolution or any delivery await, so
        // failures and deferred neighbors cannot repeatedly move an org back.
        rows.sort_unstable_by_key(key);
        if !rows.is_empty() {
            let pivot = self.offset % rows.len();
            rows.rotate_left(pivot);
        }
        self.offset = self.offset.wrapping_add(1);
        rows
    }

    fn failure(reason: &'static str) -> Vec<SamplerEvent> {
        metrics::counter!("budget_sampler_quota_mirror_failures_total", "reason" => reason)
            .increment(1);
        vec![SamplerEvent::QuotaMirrorFailed { reason }]
    }

    fn record_epoch(&mut self, epoch: Option<i32>) {
        if self.epoch != epoch {
            self.leadership_acquired();
            self.epoch = epoch;
        }
    }

    pub(crate) fn failed(&mut self) {
        // Leadership lost or reporting failed: this instance no longer vouches
        // for a count, and a stale non-zero value must not keep the alert up.
        metrics::gauge!("ingest_organizations_trusted_server_share_high").set(0.0);
        self.confirmed.clear();
    }

    pub(crate) fn leadership_acquired(&mut self) {
        self.failed();
        self.attempted = None;
        self.offset = 0;
    }

    fn acknowledge(&mut self, rows: &[Organization], skipped: u64) {
        if skipped != 0 {
            return;
        }
        for row in rows {
            let key = key(row);
            if !self.confirmed.contains_key(&key) && self.confirmed.len() == MAX_CONFIRMED {
                // No selective eviction/progress image: overflow forgets everything.
                self.confirmed.clear();
                return;
            }
            self.confirmed.insert(key, fingerprint(row));
        }
    }

    fn reject(&mut self) {
        metrics::counter!("budget_sampler_quota_mirror_rejected_organizations_total").increment(1);
        self.report_rejected("organization_rejected");
    }

    fn report_rejected(&mut self, reason: &'static str) {
        let now = Instant::now();
        if self
            .rejected_report
            .is_none_or(|at| now.saturating_duration_since(at) >= EVERY)
        {
            self.rejected_report = Some(now);
            SamplerEvent::QuotaMirrorFailed { reason }.log();
        }
    }
}

fn key(row: &Organization) -> Key {
    (row.state.organization_id, row.state.window_start)
}

fn fingerprint(row: &Organization) -> u64 {
    let mut hash = DefaultHasher::new();
    row.state.hash(&mut hash);
    let mut projects: Vec<_> = row.projects.iter().collect();
    projects.sort_unstable_by_key(|project| project.project_id);
    projects.hash(&mut hash);
    hash.finish()
}

#[derive(Clone, Copy)]
struct Plan {
    window: Option<DateTime<Utc>>,
    limits: Option<QuotaLimits>,
}

async fn resolve(
    pool: &PgPool,
    mut rows: Vec<Organization>,
    trusted_high: &AtomicU64,
) -> Result<(Vec<Organization>, u64), &'static str> {
    if rows.is_empty() {
        return Ok((rows, 0));
    }
    let organizations: Vec<_> = rows.iter().map(|row| row.state.organization_id).collect();
    let plans = sqlx::query("WITH versions AS MATERIALIZED (SELECT organization_id,window_start,window_end,window_credit,plan_kind,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit,limits_effective_at,version FROM public.organization_plan_view WHERE organization_id=ANY($1)), windows AS (SELECT DISTINCT organization_id,window_start,window_credit FROM versions WHERE window_start<=now() AND now()<window_end) SELECT DISTINCT ON (v.organization_id) v.organization_id,w.window_start,v.plan_kind,v.included_events,v.stop_point_pct,v.trusted_stop_pct,v.tolerance,v.staging_limit,w.window_credit FROM versions v LEFT JOIN windows w USING(organization_id) WHERE v.limits_effective_at<=now() ORDER BY v.organization_id,v.limits_effective_at DESC,v.version DESC")
        .bind(organizations).fetch_all(pool).await.map_err(|error| if super::error::sqlstate(&error).as_deref() == Some("57014") { "timeout" } else { "plan" })?;
    let plans = plans
        .into_iter()
        .map(|row| {
            let id = row.try_get::<Uuid, _>(0)?;
            // Inactive/missing windows have NULL credit: don't attempt to decode it.
            let window = row.try_get::<Option<DateTime<Utc>>, _>(1)?;
            let plan = window.and_then(|window| {
                plan_limits(&row).ok().map(|limits| Plan {
                    window: Some(window),
                    limits,
                })
            });
            Ok((id, plan))
        })
        .collect::<Result<BTreeMap<_, _>, sqlx::Error>>()
        .map_err(|_| "plan")?;
    trusted_high.fetch_add(count_trusted_share_high(&rows, &plans), Ordering::Relaxed);
    let skipped = resolve_rows(&mut rows, &plans);
    Ok((rows, skipped))
}

/// Organizations of the current window whose trusted production-billable count
/// is more than half of `included_events` (Q): ADR-0004 п. 9, strictly above
/// 50 %. Counted over the same rows as `resolve_rows` keeps; an organization
/// without a valid plan (`Q <= 0` never passes `QuotaLimits::valid`) or with a
/// malformed grid is not counted. No organization id leaves this function.
fn count_trusted_share_high(rows: &[Organization], plans: &BTreeMap<Uuid, Option<Plan>>) -> u64 {
    rows.iter()
        .filter(|row| {
            matches!(
                plans.get(&row.state.organization_id),
                Some(Some(Plan { window, limits: Some(limits) }))
                    if *window == Some(row.state.window_start)
                        && trusted_share_high(&row.grid, *limits)
            )
        })
        .count() as u64
}

/// Position in the 12-cell quota grid, ordered env, source, bill (the SQL
/// `ORDER BY env_kind, source_class, bill_class`, `mirror_rows::stops` reads
/// `e * 6 + s * 3 + b`); the arguments are the 1-based column codes.
const fn grid_cell(env_kind: usize, source_class: usize, bill_class: usize) -> usize {
    (env_kind - 1) * 6 + (source_class - 1) * 3 + (bill_class - 1)
}
const ENV_PRODUCTION: usize = 1;
const BILL_BILLABLE: usize = 1;
/// Production `trusted_server` billable. Widened to i128 so `2 × count` cannot
/// overflow; a negative signed count never exceeds.
const TRUSTED_PRODUCTION_BILLABLE: usize = grid_cell(
    ENV_PRODUCTION,
    SourceClass::TrustedServer.code() as usize,
    BILL_BILLABLE,
);

pub(super) fn trusted_share_high(grid: &[i64], limits: QuotaLimits) -> bool {
    limits.included_events > 0
        && grid.len() == 12
        && i128::from(grid[TRUSTED_PRODUCTION_BILLABLE]) * 2 > i128::from(limits.included_events)
}

fn resolve_rows(rows: &mut Vec<Organization>, plans: &BTreeMap<Uuid, Option<Plan>>) -> u64 {
    let before = rows.len();
    rows.retain_mut(|row| {
        if let Some(Some(plan)) = plans.get(&row.state.organization_id)
            && plan.window == Some(row.state.window_start)
        {
            row.state.stop_state = plan
                .limits
                .map_or_else(Vec::new, |limits| mirror_rows::stops(&row.grid, limits));
            true
        } else {
            false
        }
    });
    let skipped = (before - rows.len()) as u64;
    metrics::counter!("budget_sampler_quota_mirror_skipped_total", "reason" => "plan_window")
        .increment(skipped);
    skipped
}

pub(super) fn plan_limits(plan: &PgRow) -> Result<Option<QuotaLimits>, sqlx::Error> {
    let kind: &str = plan.try_get(2)?;
    if kind == "internal" {
        return Ok(None);
    }
    let limits = QuotaLimits {
        included_events: plan.try_get(3)?,
        stop_point_pct: plan.try_get(4)?,
        trusted_stop_pct: plan.try_get(5)?,
        tolerance: plan.try_get(6)?,
        staging_limit: plan.try_get(7)?,
        window_credit: plan.try_get(8)?,
        trial: kind == "trial",
    };
    if limits.valid() {
        Ok(Some(limits))
    } else {
        Err(sqlx::Error::RowNotFound)
    }
}

fn invalid_org(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .and_then(|error| error.code())
        .is_some_and(|code| code == "22023")
}

async fn send(pool: &PgPool, instance: &str, batch: Batch) -> Result<u64, sqlx::Error> {
    let mut transaction = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
        .execute(&mut *transaction)
        .await?;
    let result = sqlx::query("SELECT public.quota_state_upsert($1,$2::public.quota_state_input[],$3::public.quota_state_project_input[])")
        .bind(instance).bind(batch.states).bind(batch.projects).fetch_one(&mut *transaction).await?;
    let skipped: i32 = result.try_get(0)?;
    transaction.commit().await?;
    u64::try_from(skipped).map_err(|_| sqlx::Error::RowNotFound)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod trusted_share_tests {
    use super::*;
    use crate::http::tests::recorder::CounterLog;

    const GAUGE: &str = "ingest_organizations_trusted_server_share_high";

    fn limits(included_events: i64) -> QuotaLimits {
        QuotaLimits {
            included_events,
            stop_point_pct: 120,
            trusted_stop_pct: Some(150),
            tolerance: 0,
            staging_limit: 0,
            window_credit: 0,
            trial: false,
        }
    }

    /// Production `trusted_server` billable is the only non-zero cell.
    fn grid(trusted_production_billable: i64) -> Vec<i64> {
        let mut grid = vec![0; 12];
        grid[TRUSTED_PRODUCTION_BILLABLE] = trusted_production_billable;
        grid
    }

    #[test]
    fn strictly_more_than_half_of_q_counts() {
        let q = limits(1_000);
        assert!(!trusted_share_high(&grid(499), q));
        assert!(!trusted_share_high(&grid(500), q), "exactly half is quiet");
        assert!(trusted_share_high(&grid(501), q));
        assert!(!trusted_share_high(&grid(-9_000), q));
        // Other cells never count: public_browser production billable.
        let mut public = vec![0; 12];
        public[grid_cell(
            ENV_PRODUCTION,
            SourceClass::PublicBrowser.code() as usize,
            BILL_BILLABLE,
        )] = 900;
        assert!(!trusted_share_high(&public, q));
    }

    #[test]
    fn the_cell_is_pinned_by_the_schema_codes_not_by_a_number() {
        // env_kind production = 1, bill_class billable = 1 (seed/control.rs),
        // source_class from the enum: PublicBrowser 1, TrustedServer 2.
        assert_eq!(SourceClass::TrustedServer.code(), 2);
        assert_eq!(TRUSTED_PRODUCTION_BILLABLE, 3);
        assert_eq!(grid_cell(1, 1, 1), 0, "public production billable");
        assert_eq!(
            grid_cell(2, 2, 3),
            11,
            "last cell: staging, trusted, diagnostic"
        );
        // A count in any other cell, staging and bot included, is not trusted.
        for cell in (0..12).filter(|cell| *cell != TRUSTED_PRODUCTION_BILLABLE) {
            let mut other = vec![0; 12];
            other[cell] = 900;
            assert!(!trusted_share_high(&other, limits(1_000)), "cell {cell}");
        }
    }

    #[test]
    fn odd_q_and_huge_values_do_not_overflow() {
        assert!(!trusted_share_high(&grid(500), limits(1_001)));
        assert!(trusted_share_high(&grid(501), limits(1_001)));
        assert!(trusted_share_high(&grid(i64::MAX), limits(i64::MAX)));
        assert!(!trusted_share_high(&grid(i64::MAX / 2), limits(i64::MAX)));
    }

    #[test]
    fn zero_q_and_a_malformed_grid_never_count() {
        assert!(!trusted_share_high(&grid(1), limits(0)));
        assert!(!trusted_share_high(&grid(1), limits(-5)));
        assert!(!trusted_share_high(&[], limits(10)));
        assert!(!trusted_share_high(&[0, 0, 0, 9], limits(1)));
    }

    #[test]
    fn organizations_are_counted_per_current_window_and_valid_plan() {
        let with = |id: u128, trusted: i64| {
            let mut organization = super::super::mirror_rows::tests::organization(id, 0);
            organization.grid = grid(trusted);
            organization
        };
        let (high, low, no_plan, old_window, invalid) = (
            with(1, 600),
            with(2, 400),
            with(3, 600),
            with(4, 600),
            with(5, 600),
        );
        let plan = |organization: &Organization, window, limits| {
            (
                organization.state.organization_id,
                Some(Plan { window, limits }),
            )
        };
        let current = |organization: &Organization| Some(organization.state.window_start);
        let plans = BTreeMap::from([
            plan(&high, current(&high), Some(limits(1_000))),
            plan(&low, current(&low), Some(limits(1_000))),
            plan(
                &old_window,
                Some(DateTime::UNIX_EPOCH + chrono::Duration::days(1)),
                Some(limits(1_000)),
            ),
            plan(&invalid, current(&invalid), None),
        ]);
        let rows = [high, low, no_plan, old_window, invalid];
        assert_eq!(count_trusted_share_high(&rows, &plans), 1);
    }

    #[test]
    fn losing_leadership_or_failing_resets_the_gauge_to_zero() {
        let log = CounterLog::default();
        let _guard = metrics::set_default_local_recorder(&log);
        let mut mirror = Mirror::default();
        metrics::gauge!("ingest_organizations_trusted_server_share_high").set(3.0);
        mirror.failed();
        assert_eq!(log.gauge(GAUGE), Some(0.0));
    }
}

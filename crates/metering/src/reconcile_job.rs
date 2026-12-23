//! Daily ledger reconcile job (metering.md «Сверка») under worker leadership.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, NaiveDate, Timelike, Utc};
use sqlx::PgPool;
use thiserror::Error;
use tokio::sync::Mutex;
use tracing::warn;
use uuid::Uuid;

use crate::alerts::AlertCooldownGate;
use crate::cp::{
    self, CpError, list_billable_ledger_rows, list_data_gaps, list_deletion_exclusions,
    list_environment_projects, list_ledger_gaps, list_production_environment_ids,
    list_reconcile_organizations, list_restore_gap_hours, read_sealed_until,
};
use crate::hourly::{HourlyEvidenceRequest, OrganizationScope};
use crate::journal::fetch_hourly_evidence_with_gate;
use crate::reconcile::{
    ExclusionSpan, HourCount, ReconcileBreach, ReconcileExclusion, ReconcileResult,
    reconcile_with_clickhouse, reconcile_with_hourly_evidence,
};
use crate::series::{self, BreachSide, FailedPart};
use crate::window_close::{WindowCloseError, backfill_missing_window_closes};

/// UTC hour for the daily reconcile window (after registry jobs at 04:00).
pub const RECONCILE_UTC_HOUR: u32 = 5;

#[derive(Debug, Error)]
pub enum ReconcileJobError {
    #[error("control plane: {0}")]
    Cp(#[from] CpError),
    #[error("journal: {0}")]
    Journal(#[from] crate::hourly::HourlyError),
    #[error("window close: {0}")]
    Window(#[from] WindowCloseError),
    #[error("analytics fetch: {0}")]
    Analytics(String),
    #[error("sql: {0}")]
    Sql(#[from] sqlx::Error),
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ReconcilePassCounts {
    pub skipped_leadership: bool,
    pub organizations: usize,
    pub hourly_compared: usize,
    pub hourly_unavailable: usize,
    pub hourly_breaches: usize,
    pub ch_side_breaches: usize,
    pub window_closes_written: usize,
}

/// Daily reconcile: ledger vs Covered hourly evidence and vs CH raw+quarantine.
///
/// Leadership: in-process daily marker (same shape as NightlyRetention /
/// ScheduledRegistryJobs). `ledger_writer` has no EXECUTE on
/// `pg_try_advisory_lock` in the model; a session lock would need a new grant.
pub struct ReconcileJob {
    journal: PgPool,
    control: PgPool,
    last_daily: Arc<Mutex<Option<NaiveDate>>>,
    gate: Arc<Mutex<AlertCooldownGate>>,
    poll_interval: Duration,
}

impl std::fmt::Debug for ReconcileJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReconcileJob").finish_non_exhaustive()
    }
}

impl ReconcileJob {
    pub fn new(journal: PgPool, control: PgPool, poll_interval: Duration) -> Self {
        Self {
            journal,
            control,
            last_daily: Arc::new(Mutex::new(None)),
            gate: Arc::new(Mutex::new(AlertCooldownGate::coverage_reconcile())),
            poll_interval,
        }
    }

    pub async fn run_due<F, Fut>(
        &self,
        fetch_ch: &F,
    ) -> Result<ReconcilePassCounts, ReconcileJobError>
    where
        F: Fn(Uuid, DateTime<Utc>, DateTime<Utc>, &[Uuid]) -> Fut + Sync,
        Fut: Future<Output = Result<Vec<HourCount>, String>> + Send,
    {
        self.run_due_with_wall(Utc::now(), fetch_ch).await
    }

    pub async fn run_due_with_wall<F, Fut>(
        &self,
        wall: DateTime<Utc>,
        fetch_ch: &F,
    ) -> Result<ReconcilePassCounts, ReconcileJobError>
    where
        F: Fn(Uuid, DateTime<Utc>, DateTime<Utc>, &[Uuid]) -> Fut + Sync,
        Fut: Future<Output = Result<Vec<HourCount>, String>> + Send,
    {
        if wall.hour() != RECONCILE_UTC_HOUR {
            return Ok(ReconcilePassCounts::default());
        }
        let mut last = self.last_daily.lock().await;
        if *last == Some(wall.date_naive()) {
            return Ok(ReconcilePassCounts::default());
        }
        let counts = self.run_pass(wall, fetch_ch).await?;
        if !counts.skipped_leadership {
            *last = Some(wall.date_naive());
        }
        Ok(counts)
    }

    /// Force one pass (tests / hooks): ignores the UTC-hour gate.
    pub async fn run_pass<F, Fut>(
        &self,
        now: DateTime<Utc>,
        fetch_ch: &F,
    ) -> Result<ReconcilePassCounts, ReconcileJobError>
    where
        F: Fn(Uuid, DateTime<Utc>, DateTime<Utc>, &[Uuid]) -> Fut + Sync,
        Fut: Future<Output = Result<Vec<HourCount>, String>> + Send,
    {
        let sealed_until = read_sealed_until(&self.control).await?;
        let Some(sealed_until) = sealed_until else {
            return Ok(ReconcilePassCounts::default());
        };

        // Previous UTC day, clipped to sealed hours.
        let day = (now.date_naive() - chrono::Duration::days(1))
            .and_hms_opt(0, 0, 0)
            .expect("yesterday midnight")
            .and_utc();
        let from_hour = day;
        let mut to_hour = day + chrono::Duration::days(1);
        if sealed_until + chrono::Duration::hours(1) < to_hour {
            to_hour = sealed_until + chrono::Duration::hours(1);
        }
        if from_hour >= to_hour {
            let mut tx = self.control.begin().await?;
            let window_closes_written =
                backfill_missing_window_closes(&mut tx, sealed_until, now).await?;
            tx.commit().await?;
            series::reconcile_pass_succeeded(now);
            return Ok(ReconcilePassCounts {
                window_closes_written,
                ..ReconcilePassCounts::default()
            });
        }

        // Production env ids once per pass (not once per organization).
        let production_envs = list_production_environment_ids(&self.control).await?;
        let env_projects: HashMap<Uuid, Uuid> = list_environment_projects(&self.control)
            .await?
            .into_iter()
            .collect();
        let exclusions = build_exclusions(&self.control, &env_projects, from_hour, to_hour).await?;
        let orgs = list_reconcile_organizations(&self.control, from_hour, to_hour).await?;
        let mut gate = self.gate.lock().await;
        let mut counts = ReconcilePassCounts {
            organizations: orgs.len(),
            ..ReconcilePassCounts::default()
        };

        for organization_id in orgs {
            let ledger_rows =
                list_billable_ledger_rows(&self.control, organization_id, from_hour, to_hour)
                    .await?;
            let ledger = fold_ledger_hours(&ledger_rows, &env_projects);

            let request = HourlyEvidenceRequest {
                operation_id: Uuid::new_v4(),
                dataset_id: Uuid::nil(),
                activation_id: Uuid::nil(),
                epoch: 0,
                from_hour,
                to_hour,
                organization_scope: OrganizationScope::One(organization_id),
            };
            let mut journal = self.journal.acquire().await?;
            let evidence =
                fetch_hourly_evidence_with_gate(&mut journal, request, now, &mut gate).await?;
            match reconcile_with_hourly_evidence(&ledger, &evidence, &exclusions, now, &mut gate) {
                ReconcileResult::Compared { breaches } => {
                    counts.hourly_compared += 1;
                    counts.hourly_breaches = counts.hourly_breaches.saturating_add(breaches.len());
                    log_breaches(BreachSide::Hourly, &breaches);
                }
                ReconcileResult::Unavailable { .. } => {
                    counts.hourly_unavailable += 1;
                }
            }

            let ch = (fetch_ch)(organization_id, from_hour, to_hour, &production_envs)
                .await
                .map_err(ReconcileJobError::Analytics)?;
            let ch_exclusions: Vec<ExclusionSpan> = exclusions
                .iter()
                .cloned()
                .chain(
                    restore_gap_exclusions(
                        &self.control,
                        &env_projects,
                        organization_id,
                        from_hour,
                        to_hour,
                    )
                    .await?,
                )
                .collect();
            let ch_breaches =
                reconcile_with_clickhouse(&ledger, &ch, &ch_exclusions, now, &mut gate);
            counts.ch_side_breaches = counts.ch_side_breaches.saturating_add(ch_breaches.len());
            log_breaches(BreachSide::Ch, &ch_breaches);
        }

        let mut tx = self.control.begin().await?;
        counts.window_closes_written =
            backfill_missing_window_closes(&mut tx, sealed_until, now).await?;
        tx.commit().await?;
        series::reconcile_pass_succeeded(now);
        Ok(counts)
    }

    pub async fn run_loop<S, F, Fut>(
        &self,
        shutdown: S,
        fetch_ch: F,
    ) -> Result<(), ReconcileJobError>
    where
        S: Future<Output = ()> + Send,
        F: Fn(Uuid, DateTime<Utc>, DateTime<Utc>, &[Uuid]) -> Fut + Send + Sync,
        Fut: Future<Output = Result<Vec<HourCount>, String>> + Send,
    {
        tokio::pin!(shutdown);
        series::init_reconcile();
        let mut ticker = tokio::time::interval(self.poll_interval);
        loop {
            tokio::select! {
                biased;
                () = &mut shutdown => return Ok(()),
                _ = ticker.tick() => {
                    match self.run_due(&fetch_ch).await {
                        Ok(_) => {}
                        Err(error) => {
                            series::count_failure(FailedPart::ReconcilePass);
                            warn!(
                                target: "metrilark_metering::reconcile",
                                code = "ledger_reconcile_failed",
                                ?error,
                                "ledger reconcile pass failed"
                            );
                        }
                    }
                }
            }
        }
    }
}

fn fold_ledger_hours(
    rows: &[cp::LedgerBillableRow],
    env_projects: &HashMap<Uuid, Uuid>,
) -> Vec<HourCount> {
    let mut folded: HashMap<(Uuid, Option<Uuid>, DateTime<Utc>), i64> = HashMap::new();
    for row in rows {
        let project_id = env_projects.get(&row.environment_id).copied();
        let key = (row.organization_id, project_id, row.hour_utc);
        *folded.entry(key).or_insert(0) = folded
            .get(&key)
            .copied()
            .unwrap_or(0)
            .saturating_add(row.units);
    }
    let mut out: Vec<HourCount> = folded
        .into_iter()
        .map(
            |((organization_id, project_id, hour_utc), units)| HourCount {
                hour_utc,
                organization_id,
                project_id,
                units,
            },
        )
        .collect();
    out.sort_by_key(|row| (row.organization_id, row.project_id, row.hour_utc));
    out
}

async fn build_exclusions(
    pool: &PgPool,
    env_projects: &HashMap<Uuid, Uuid>,
    from_hour: DateTime<Utc>,
    to_hour: DateTime<Utc>,
) -> Result<Vec<ExclusionSpan>, ReconcileJobError> {
    let mut out = Vec::new();
    for row in list_deletion_exclusions(pool).await? {
        match row.kind.as_str() {
            "organization" => {
                if let Some(organization_id) = row.organization_id {
                    out.push(ExclusionSpan {
                        organization_id: Some(organization_id),
                        project_id: None,
                        from: from_hour,
                        to: to_hour - chrono::Duration::hours(1),
                        reason: ReconcileExclusion::DeletionRegistry,
                    });
                }
            }
            "project" => {
                if let Some(project_id) = row.project_id {
                    out.push(ExclusionSpan {
                        organization_id: row.organization_id,
                        project_id: Some(project_id),
                        from: from_hour,
                        to: to_hour - chrono::Duration::hours(1),
                        reason: ReconcileExclusion::DeletionRegistry,
                    });
                }
            }
            _ => {}
        }
    }
    for gap in list_data_gaps(pool).await? {
        let _ = env_projects.get(&gap.environment_id);
        out.push(ExclusionSpan {
            organization_id: None,
            project_id: Some(gap.project_id),
            from: gap.from_ts,
            to: gap.to_ts,
            reason: ReconcileExclusion::DataGap,
        });
    }
    for gap in list_ledger_gaps(pool).await? {
        out.push(ExclusionSpan {
            organization_id: gap.organization_id,
            project_id: None,
            from: gap.from_hour,
            to: gap.to_hour,
            reason: ReconcileExclusion::LedgerGap,
        });
    }
    Ok(out)
}

async fn restore_gap_exclusions(
    pool: &PgPool,
    env_projects: &HashMap<Uuid, Uuid>,
    organization_id: Uuid,
    from_hour: DateTime<Utc>,
    to_hour: DateTime<Utc>,
) -> Result<Vec<ExclusionSpan>, ReconcileJobError> {
    let rows = list_restore_gap_hours(pool, from_hour, to_hour).await?;
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for row in rows {
        if row.organization_id != organization_id {
            continue;
        }
        let project_id = env_projects.get(&row.environment_id).copied();
        let key = (row.hour_utc, project_id);
        if !seen.insert(key) {
            continue;
        }
        out.push(ExclusionSpan {
            organization_id: Some(organization_id),
            project_id,
            from: row.hour_utc,
            to: row.hour_utc,
            reason: ReconcileExclusion::RestoreGapVersusClickhouse,
        });
    }
    Ok(out)
}

fn log_breaches(side: BreachSide, breaches: &[ReconcileBreach]) {
    series::count_breaches(side, breaches.len());
    let side = side.label();
    for breach in breaches {
        warn!(
            target: "metrilark_metering::reconcile",
            code = "ledger_reconcile_breach",
            side,
            organization_id = %breach.organization_id,
            project_id = ?breach.project_id,
            hour_utc = %breach.hour_utc,
            ledger_units = breach.ledger_units,
            evidence_units = breach.evidence_units,
            difference = breach.difference,
            threshold = breach.threshold,
            "ledger reconcile threshold breached"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daily_window_is_utc_hour_5() {
        assert_eq!(RECONCILE_UTC_HOUR, 5);
        let date = NaiveDate::from_ymd_opt(2026, 12, 7).unwrap();
        let at = |h| date.and_hms_opt(h, 0, 0).unwrap().and_utc();
        assert_ne!(at(4).hour(), RECONCILE_UTC_HOUR);
        assert_eq!(at(5).hour(), RECONCILE_UTC_HOUR);
    }

    #[test]
    fn logged_breaches_are_counted_by_side() {
        let breach = ReconcileBreach {
            organization_id: Uuid::from_u128(1),
            project_id: None,
            hour_utc: Utc::now(),
            ledger_units: 5_000,
            evidence_units: 0,
            difference: 5_000,
            threshold: 1_000,
        };
        let recorded = crate::series::recorder::Recorded::default();
        recorded.run(|| {
            log_breaches(BreachSide::Hourly, &[breach.clone(), breach.clone()]);
            log_breaches(BreachSide::Ch, &[breach]);
            log_breaches(BreachSide::Ch, &[]);
        });
        let count = |side| recorded.counter("ledger_reconcile_breaches_total", &[("side", side)]);
        assert_eq!(count("hourly"), Some(2.0));
        assert_eq!(count("ch"), Some(1.0));
    }

    #[test]
    fn folds_ledger_rows_by_project() {
        let org = Uuid::from_u128(1);
        let env = Uuid::from_u128(2);
        let project = Uuid::from_u128(3);
        let hour = Utc::now();
        let map = HashMap::from([(env, project)]);
        let rows = [cp::LedgerBillableRow {
            organization_id: org,
            environment_id: env,
            hour_utc: hour,
            units: 4,
        }];
        let out = fold_ledger_hours(&rows, &map);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].project_id, Some(project));
        assert_eq!(out[0].units, 4);
    }
}

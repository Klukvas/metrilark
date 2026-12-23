//! SQL-backed night retention under the `cp_collector` role.

use super::dates::{
    is_short_retention, paid_floor_targets, raise_floor, retention_paused, trial_floor_targets,
};
use chrono::{DateTime, NaiveDate, NaiveTime, TimeZone, Utc};
use sqlx::PgPool;
use thiserror::Error;
use tracing::{info, warn};
use uuid::Uuid;

/// Outcome of one night retention pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RetentionCounts {
    pub paused: bool,
    pub projects_touched: u64,
    pub floors_raised: u64,
    pub digests_deleted: u64,
    pub gaps_deleted: u64,
    pub held_skipped: u64,
    pub billing_missing: u64,
}

/// Failures talking to control-plane PostgreSQL.
#[derive(Debug, Error)]
pub enum RetentionError {
    #[error("control-plane database error: {0}")]
    Db(#[from] sqlx::Error),
    #[error("control-plane clock unavailable")]
    ClockUnavailable,
    #[error("organization billing state missing")]
    BillingStateMissing,
}

type BillingStates = std::collections::HashMap<Uuid, (String, Option<DateTime<Utc>>)>;

/// The view's columns are nullable to the driver, never in the data: a NULL
/// stops the run as the decode error it used to be, never a silent default.
fn billing_states(
    rows: impl Iterator<Item = (Option<Uuid>, Option<String>, Option<DateTime<Utc>>)>,
) -> Result<BillingStates, RetentionError> {
    rows.map(|row| match row {
        (Some(organization), Some(state), unpaid_since) => {
            Ok((organization, (state, unpaid_since)))
        }
        _ => Err(RetentionError::BillingStateMissing),
    })
    .collect()
}

/// Night retention runner. The pool must connect as `cp_collector`.
#[derive(Debug, Clone)]
pub struct RetentionJob {
    pool: PgPool,
}

impl RetentionJob {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub(super) async fn server_now(&self) -> Result<DateTime<Utc>, RetentionError> {
        let row = sqlx::query!("/*cp:retention_clock*/ SELECT now() AS server_now")
            .fetch_one(&self.pool)
            .await?;
        row.server_now.ok_or(RetentionError::ClockUnavailable)
    }

    /// Run with the database clock (`now()`).
    pub async fn run(&self) -> Result<RetentionCounts, RetentionError> {
        let now = self.server_now().await?;
        self.run_at(now).await
    }

    /// Run with an injected clock (tests / deterministic fixtures).
    pub async fn run_at(&self, now: DateTime<Utc>) -> Result<RetentionCounts, RetentionError> {
        let mut tx = self.pool.begin().await?;
        let pause_jobs = sqlx::query!(
            "/*cp:retention_pause*/ SELECT job FROM public.maintenance_pause WHERE job IN ('retention','all')"
        )
        .fetch_all(&mut *tx)
        .await?;
        if retention_paused(pause_jobs.iter().map(|row| row.job.as_str())) {
            info!(target: "metrilark_processing::retention", "retention paused; no-op");
            return Ok(RetentionCounts {
                paused: true,
                ..RetentionCounts::default()
            });
        }

        let today = now.date_naive();
        let (trial_raw, trial_agg) = trial_floor_targets(today);
        let (paid_raw, paid_agg) = paid_floor_targets(today);

        let projects = sqlx::query!(
            "/*cp:retention_projects*/ SELECT id,organization_id,raw_floor_date,agg_floor_date FROM public.project WHERE deleted_at IS NULL"
        )
        .fetch_all(&mut *tx)
        .await?;
        let billing = sqlx::query!(
            "/*cp:retention_billing*/ SELECT organization_id,billing_state,unpaid_since FROM public.organization_billing_state WHERE organization_id IS NOT NULL"
        )
        .fetch_all(&mut *tx)
        .await?;
        let holds = sqlx::query!(
            "/*cp:retention_holds*/ SELECT kind,organization_id,project_id FROM public.registry_hold WHERE confirmed_at IS NULL AND voided_at IS NULL"
        )
        .fetch_all(&mut *tx)
        .await?;

        let billing_by_org = billing_states(
            billing
                .into_iter()
                .map(|row| (row.organization_id, row.billing_state, row.unpaid_since)),
        )?;
        // data-model.md `registry_hold`: "runner, retention и exports_purge held-записи пропускают."
        let held_orgs: std::collections::HashSet<Uuid> = holds
            .iter()
            .filter(|row| row.kind == "organization")
            .filter_map(|row| row.organization_id)
            .collect();
        let held_projects: std::collections::HashSet<Uuid> = holds
            .iter()
            .filter(|row| row.kind == "project")
            .filter_map(|row| row.project_id)
            .collect();

        let mut counts = RetentionCounts::default();
        for project in projects {
            if held_projects.contains(&project.id) || held_orgs.contains(&project.organization_id) {
                counts.held_skipped += 1;
                continue;
            }
            // organization_billing_state is FROM organization, so every live org
            // has a row including billing_state = none. A missing row is anomalous;
            // treat it as none (no subscription) rather than skipping the project.
            let (billing_state, unpaid_since) = match billing_by_org.get(&project.organization_id) {
                Some((state, unpaid)) => (state.as_str(), *unpaid),
                None => {
                    counts.billing_missing += 1;
                    warn!(
                        target: "metrilark_processing::retention",
                        project_id = %project.id,
                        organization_id = %project.organization_id,
                        "retention billing row missing; treating as none"
                    );
                    ("none", None)
                }
            };
            counts.projects_touched += 1;
            let short = is_short_retention(billing_state, unpaid_since, now);
            let (raw_target, agg_target) = if short {
                (trial_raw, trial_agg)
            } else {
                (paid_raw, paid_agg)
            };
            let new_raw = raise_floor(project.raw_floor_date, raw_target);
            let new_agg = raise_floor(project.agg_floor_date, agg_target);
            if Some(new_raw) != project.raw_floor_date || Some(new_agg) != project.agg_floor_date {
                sqlx::query!(
                    "/*cp:retention_floor_update*/ UPDATE public.project SET raw_floor_date=$2,agg_floor_date=$3 WHERE id=$1",
                    project.id,
                    new_raw,
                    new_agg
                )
                .execute(&mut *tx)
                .await?;
                counts.floors_raised += 1;
            }

            let digests = sqlx::query!(
                "/*cp:retention_digest_delete*/ DELETE FROM public.frozen_day_digest WHERE project_id=$1 AND analytic_date<$2",
                project.id,
                new_agg
            )
            .execute(&mut *tx)
            .await?
            .rows_affected();
            counts.digests_deleted += digests;

            // Gap cutoff is UTC midnight of the agg floor (analytic calendar is UTC dates).
            let gap_cutoff = floor_day_start(new_agg);
            let gaps = sqlx::query!(
                "/*cp:retention_gaps_delete*/ DELETE FROM public.data_gaps WHERE project_id=$1 AND to_ts<$2",
                project.id,
                gap_cutoff
            )
            .execute(&mut *tx)
            .await?
            .rows_affected();
            counts.gaps_deleted += gaps;
        }

        tx.commit().await?;
        info!(
            target: "metrilark_processing::retention",
            projects = counts.projects_touched,
            floors = counts.floors_raised,
            digests = counts.digests_deleted,
            gaps = counts.gaps_deleted,
            held_skipped = counts.held_skipped,
            billing_missing = counts.billing_missing,
            "retention pass complete"
        );
        Ok(counts)
    }
}

fn floor_day_start(floor: NaiveDate) -> DateTime<Utc> {
    Utc.from_utc_datetime(&floor.and_time(NaiveTime::MIN))
}

#[cfg(test)]
mod tests {
    use super::super::dates::retention_paused;
    use super::{RetentionError, billing_states, floor_day_start};
    use chrono::NaiveDate;
    use uuid::Uuid;

    #[test]
    fn pause_helper_matches_sql_filter() {
        assert!(retention_paused(["retention", "reports"]));
        assert!(!retention_paused(["reports"]));
    }

    #[test]
    fn gap_cutoff_is_utc_midnight_of_floor() {
        let floor = NaiveDate::from_ymd_opt(2026, 9, 7).expect("date");
        assert_eq!(
            floor_day_start(floor).to_rfc3339(),
            "2026-09-07T00:00:00+00:00"
        );
    }

    #[test]
    fn a_null_billing_state_stops_the_run() {
        let organization = Uuid::nil();
        let states =
            billing_states([(Some(organization), Some("paid".to_owned()), None)].into_iter())
                .expect("states");
        assert_eq!(states[&organization].0, "paid");
        let missing = billing_states([(Some(organization), None, None)].into_iter());
        assert!(matches!(missing, Err(RetentionError::BillingStateMissing)));
    }
}

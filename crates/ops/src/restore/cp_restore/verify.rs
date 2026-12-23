//! The `cp_restore` reads of `restore verify` (ADR-0008 п. 14 step 15,
//! 4-07 S23a): every stored `frozen_day_digest` row and every project's
//! floors, both in keyset pages, so a large control plane never comes back in
//! one result.
use super::{RestoreReadError, RestoreReader};
use chrono::NaiveDate;
use uuid::Uuid;

const PAGE: usize = 1_000;

/// A project's retention floors; `None` where it has none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProjectFloors {
    pub project_id: Uuid,
    pub raw: Option<NaiveDate>,
    pub agg: Option<NaiveDate>,
}

/// One `frozen_day_digest` row as the builder wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredDigest {
    pub project_id: Uuid,
    pub environment_id: Uuid,
    pub analytic_date: NaiveDate,
    pub metrics_v: i16,
    pub visitors: i64,
    pub visits: i64,
    pub pageviews: i64,
    pub events: i64,
    pub dim_hash: Vec<u8>,
}

impl RestoreReader {
    /// Every digest row in primary-key order; `visit` sees each page and
    /// keeps what it needs, so only the caller's choice stays in memory.
    pub async fn frozen_digests(
        &self,
        mut visit: impl FnMut(Vec<StoredDigest>),
    ) -> Result<(), RestoreReadError> {
        let limit = i64::try_from(PAGE).unwrap_or(i64::MAX);
        // No real row has the nil project, so the date only has to be valid.
        let mut after = (Uuid::nil(), Uuid::nil(), NaiveDate::default());
        loop {
            let page = sqlx::query!(
                "/*cp:restore_verify_frozen_days*/ SELECT project_id,environment_id,analytic_date,metrics_v,visitors,visits,pageviews,events,dim_hash FROM public.frozen_day_digest WHERE (project_id,environment_id,analytic_date)>($1,$2,$3) ORDER BY project_id,environment_id,analytic_date LIMIT $4",
                after.0,
                after.1,
                after.2,
                limit
            )
            .fetch_all(&self.pool)
            .await?;
            let is_last = page.len() < PAGE;
            if let Some(row) = page.last() {
                after = (row.project_id, row.environment_id, row.analytic_date);
            }
            visit(
                page.into_iter()
                    .map(|row| StoredDigest {
                        project_id: row.project_id,
                        environment_id: row.environment_id,
                        analytic_date: row.analytic_date,
                        metrics_v: row.metrics_v,
                        visitors: row.visitors,
                        visits: row.visits,
                        pageviews: row.pageviews,
                        events: row.events,
                        dim_hash: row.dim_hash,
                    })
                    .collect(),
            );
            if is_last {
                return Ok(());
            }
        }
    }

    /// `(project, environment)` of every environment, as step 14 reads them.
    pub async fn environments(&self) -> Result<Vec<(Uuid, Uuid)>, RestoreReadError> {
        super::ch_steps::environments(&self.pool).await
    }

    /// Both floors of every project that has one: below `raw_floor_date`
    /// raw is gone, so `agg_day` cannot be recounted there; below
    /// `agg_floor_date` `agg_day` itself is gone, so a frozen digest has
    /// nothing left to match.
    pub async fn floors(&self) -> Result<Vec<ProjectFloors>, RestoreReadError> {
        let limit = i64::try_from(PAGE).unwrap_or(i64::MAX);
        let mut after = Uuid::nil();
        let mut floors = Vec::new();
        loop {
            let page = sqlx::query!(
                "/*cp:restore_verify_floors*/ SELECT id,raw_floor_date,agg_floor_date FROM public.project WHERE (raw_floor_date IS NOT NULL OR agg_floor_date IS NOT NULL) AND id>$1 ORDER BY id LIMIT $2",
                after,
                limit
            )
            .fetch_all(&self.pool)
            .await?;
            let is_last = page.len() < PAGE;
            if let Some(row) = page.last() {
                after = row.id;
            }
            floors.extend(page.into_iter().map(|row| ProjectFloors {
                project_id: row.id,
                raw: row.raw_floor_date,
                agg: row.agg_floor_date,
            }));
            if is_last {
                return Ok(floors);
            }
        }
    }
}

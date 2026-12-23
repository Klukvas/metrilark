//! Day builder job: maintenance pause, leader lock, REPLACE, freeze, night verify.

use super::ch::{self, BuildChError, BuildDayRequest};
use super::freeze::{DayTotals, FrozenDayDigest, dim_hash_from_rows, freeze_digest};
use super::plan::{
    CURRENT_METRICS_V, ProjectDay, SourceCursor, builder_paused, day_is_closed,
    latest_closable_date, needs_rebuild,
};
use super::stored;
use super::verify::{VerifyOutcome, compare_day, night_verify_dates};
use crate::journal::LeaderSession;
use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use clickhouse::Client;
use metrilark_ingestion::time::{TimezoneHistory, project_timezone};
use sqlx::PgPool;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use thiserror::Error;
use tracing::{error, info, warn};
use uuid::Uuid;

/// Closed alert code for night `agg_day` mismatch (operations «Ночная сверка»).
pub const AGG_DAY_VERIFY_MISMATCH_CODE: &str =
    metrilark_core::telemetry::catalog::AGG_DAY_VERIFY_MISMATCH;

/// Days one ordinary run builds at most; the rest wait for the next run.
const MAX_BUILDS_PER_RUN: u64 = 64;
/// Candidate days read per query (keyset pages, oldest first).
const CANDIDATE_PAGE: u64 = 256;

/// Unix time of the last ordinary pass that left nothing behind
/// (`day_builder_lag`). The time of the first pass until one catches up.
pub const CAUGHT_UP_GAUGE: &str = "day_builder_caught_up_timestamp_seconds";

const CANDIDATE_DAYS: &str = include_str!("candidate_days.ch.sql");

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BuilderCounts {
    pub paused: bool,
    pub leader_contended: bool,
    pub days_built: u64,
    pub days_skipped: u64,
    /// Closed days still needing a build that this run left to a later one
    /// (the per-run build cap, the leader lock held elsewhere).
    pub days_deferred: u64,
    pub digests_written: u64,
    pub verify_mismatches: u64,
}

impl BuilderCounts {
    /// The pass ran, was not held off by a pause or by another leader, and
    /// left no closed day to a later run.
    pub fn is_caught_up(&self) -> bool {
        !self.paused && !self.leader_contended && self.days_deferred == 0
    }
}

/// What a run reads once and every day of it shares.
struct RunInputs {
    now: DateTime<Utc>,
    explicit: bool,
    /// `false` only for the restore's own rebuild.
    honor_pause: bool,
    processed_until: DateTime<Utc>,
    source: SourceCursor,
    registry: crate::registry::RegistrySnapshot,
}

/// Whether a run goes on after one day.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flow {
    Continue,
    Paused,
}

#[derive(Debug, Error)]
pub enum BuilderError {
    #[error("control-plane database error: {0}")]
    Db(#[from] sqlx::Error),
    #[error(transparent)]
    ClickHouse(#[from] BuildChError),
    #[error("journal leader: {0}")]
    Leader(#[from] crate::journal::LeaderError),
    #[error(transparent)]
    Registry(#[from] crate::registry::RegistryError),
    #[error("control-plane clock unavailable")]
    ClockUnavailable,
    #[error("project timezone unavailable: {0}")]
    Timezone(&'static str),
}

/// Day builder. ClickHouse client must be the `builder` user; CP pool `cp_collector`;
/// the process's `worker_reader` leader session, shared with processing.
#[derive(Clone)]
pub struct DayBuilder {
    pub builder_ch: Client,
    pub collector: PgPool,
    pub leader: LeaderSession,
    /// Stream whose checkpoint `processed_until` closes days.
    pub stream: String,
    /// Shared by clones: the lag gauge has been put at 0 by some pass.
    series_started: Arc<AtomicBool>,
}

impl std::fmt::Debug for DayBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DayBuilder")
            .field("stream", &self.stream)
            .finish_non_exhaustive()
    }
}

impl DayBuilder {
    pub fn new(
        builder_ch: Client,
        collector: PgPool,
        leader: LeaderSession,
        stream: String,
    ) -> Self {
        Self {
            builder_ch,
            collector,
            leader,
            stream,
            series_started: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Puts the lag gauge at the time of the first pass, once. A start time
    /// and not 0, so a restart keeps the full lag threshold as its grace; a
    /// builder that never catches up still alerts after it. Not in `new`: the
    /// builder is constructed before the metrics recorder is installed, and a
    /// gauge set then goes to the no-op recorder and is lost.
    fn start_series(&self, now: DateTime<Utc>) {
        start_series_once(&self.series_started, now);
    }

    pub async fn run(&self) -> Result<BuilderCounts, BuilderError> {
        let now = self.server_now().await?;
        self.run_at(now).await
    }

    pub async fn server_now(&self) -> Result<DateTime<Utc>, BuilderError> {
        let row = sqlx::query!("/*cp:builder_clock*/ SELECT now() AS server_now")
            .fetch_one(&self.collector)
            .await?;
        row.server_now.ok_or(BuilderError::ClockUnavailable)
    }

    /// Ordinary dirty-day pass: acquire/release the processing leader lock per day
    /// so ingestion processing is not blocked for the whole candidate set; night
    /// verify runs without the lock (read-only).
    pub async fn run_at(&self, now: DateTime<Utc>) -> Result<BuilderCounts, BuilderError> {
        self.run_at_inner(now, false, None, true).await
    }

    /// Explicit rebuild (key deletion / restore / `metrics_v` bump). Library entry
    /// for 4-06 / 4-07 callers — no CLI here. Always runs ADR-0006 §6 step 1.
    pub async fn rebuild_explicit(
        &self,
        days: &[ProjectDay],
        now: DateTime<Utc>,
    ) -> Result<BuilderCounts, BuilderError> {
        self.run_at_inner(now, true, Some(days), true).await
    }

    /// The explicit rebuild of `restore run` step 12 (4-07 S23b): the restore
    /// itself holds the `all` pause row (and may hold `deletion_runner`), so
    /// honouring them would make its own rebuild a no-op. The caller holds
    /// the processing leader key with the worker stopped, which is what keeps
    /// the deletion runner (a worker job) and the ordinary builder away.
    pub async fn rebuild_during_restore(
        &self,
        days: &[ProjectDay],
        now: DateTime<Utc>,
    ) -> Result<BuilderCounts, BuilderError> {
        self.run_at_inner(now, true, Some(days), false).await
    }

    async fn run_at_inner(
        &self,
        now: DateTime<Utc>,
        explicit: bool,
        only: Option<&[ProjectDay]>,
        honor_pause: bool,
    ) -> Result<BuilderCounts, BuilderError> {
        self.start_series(now);
        let mut counts = BuilderCounts::default();
        if honor_pause && self.is_paused().await? {
            info!(target: "metrilark_processing::builder", "builder paused; no-op");
            counts.paused = true;
            return Ok(counts);
        }

        let run = RunInputs {
            now,
            explicit,
            honor_pause,
            processed_until: self.fetch_processed_until().await?,
            source: self.checkpoint_source().await?,
            registry: crate::registry::load_snapshot(&self.collector).await?,
        };
        let flow = match only {
            Some(days) => self.build_listed(&run, days, &mut counts).await?,
            None => self.build_dirty(&run, &mut counts).await?,
        };
        if flow == Flow::Paused {
            return Ok(counts);
        }

        // Night verify is read-only — outside the leader lock (M1).
        if !explicit {
            counts.verify_mismatches = self.night_verify(now.date_naive(), &run.registry).await?;
        }
        // Only the ordinary pass says anything about lag: an explicit rebuild
        // (deletion, restore) builds a listed set, not what is due.
        publish_caught_up(&counts, only.is_none() && honor_pause && !explicit, now);
        Ok(counts)
    }

    async fn build_listed(
        &self,
        run: &RunInputs,
        days: &[ProjectDay],
        counts: &mut BuilderCounts,
    ) -> Result<Flow, BuilderError> {
        for day in days {
            if self.build_one(run, *day, counts).await? == Flow::Paused {
                return Ok(Flow::Paused);
            }
        }
        Ok(Flow::Continue)
    }

    /// Ordinary pass over the dirty days not yet covered by their marker,
    /// oldest first, in keyset pages: covered and unclosable days never come
    /// back, so a new closed day waits only for older uncovered ones (review
    /// 3-07 B1). At most [`MAX_BUILDS_PER_RUN`] builds per run.
    async fn build_dirty(
        &self,
        run: &RunInputs,
        counts: &mut BuilderCounts,
    ) -> Result<Flow, BuilderError> {
        let Some(closed_through) = latest_closable_date(run.processed_until) else {
            return Ok(Flow::Continue);
        };
        let mut after = None;
        loop {
            let page = self.candidate_days(closed_through, after).await?;
            for day in &page {
                if counts.days_built >= MAX_BUILDS_PER_RUN {
                    counts.days_deferred += 1;
                    return Ok(Flow::Continue);
                }
                if self.build_one(run, *day, counts).await? == Flow::Paused {
                    return Ok(Flow::Paused);
                }
            }
            match page.last() {
                Some(last) if page.len() as u64 == CANDIDATE_PAGE => after = Some(*last),
                _ => return Ok(Flow::Continue),
            }
        }
    }

    /// One project-day: closed check, leader lock, marker check, REPLACE.
    async fn build_one(
        &self,
        run: &RunInputs,
        day: ProjectDay,
        counts: &mut BuilderCounts,
    ) -> Result<Flow, BuilderError> {
        let history = match self.project_timezone_history(day.project_id).await {
            Ok(history) => history,
            // Stale dirty_days after project delete / foreign fixture rows.
            Err(BuilderError::Timezone("project row missing")) => {
                warn!(
                    target: "metrilark_processing::builder",
                    project_id = %day.project_id,
                    "skip dirty day: project missing from control plane"
                );
                counts.days_skipped += 1;
                return Ok(Flow::Continue);
            }
            Err(other) => return Err(other),
        };
        if !run.explicit && !day_is_closed(run.processed_until, day.analytic_date, &history) {
            counts.days_skipped += 1;
            return Ok(Flow::Continue);
        }
        // Leader lock around one day's REPLACE (M1): a turn on the process's
        // leader session, so processing waits for the day and not for the
        // whole candidate set. The lock stays with the session (it has no
        // release); the turn ends with the day.
        let mut turn = self.leader.turn().await?;
        match crate::journal::processing_leader_try(turn.connection()).await {
            Ok(()) => {}
            Err(crate::journal::LeaderError::Contended) => {
                counts.leader_contended = true;
                counts.days_skipped += 1;
                counts.days_deferred += 1;
                return Ok(Flow::Continue);
            }
            Err(other) => {
                turn.discard();
                return Err(other.into());
            }
        }
        // Re-check pause under lock so deletion_runner wins mutual exclusion.
        if run.honor_pause && self.is_paused().await? {
            info!(target: "metrilark_processing::builder", "builder paused; no-op");
            counts.paused = true;
            return Ok(Flow::Paused);
        }

        let marker = ch::fetch_marker(&self.builder_ch, day).await?;
        let dirty = ch::fetch_max_dirty(&self.builder_ch, day).await?;
        if !needs_rebuild(marker, dirty, run.explicit) {
            counts.days_skipped += 1;
            return Ok(Flow::Continue);
        }
        let req = BuildDayRequest {
            day: day.analytic_date,
            rebuild: vec![(day.project_id, day.environment_id)],
            source: run.source,
            registry: run.registry.clone(),
            // Step 1 whenever a marker already exists or the command is explicit.
            invalidate_marker_first: run.explicit || marker.is_some(),
        };
        ch::replace_day(&self.builder_ch, &req).await?;
        counts.days_built += 1;

        if let Some(floor) = self.raw_floor(day.project_id).await?
            && day.analytic_date < floor
            && self.write_freeze_digest(day, run.now).await?
        {
            counts.digests_written += 1;
        }
        drop(turn);
        Ok(Flow::Continue)
    }

    async fn is_paused(&self) -> Result<bool, BuilderError> {
        let rows = sqlx::query!(
            "/*cp:builder_pause*/ SELECT job FROM public.maintenance_pause WHERE job IN ('all','deletion_runner')"
        )
        .fetch_all(&self.collector)
        .await?;
        Ok(builder_paused(rows.iter().map(|row| row.job.as_str())))
    }

    /// Project timezone history from control plane (cp_collector SELECT on `project`).
    pub async fn project_timezone_history(
        &self,
        project_id: Uuid,
    ) -> Result<TimezoneHistory, BuilderError> {
        let row = sqlx::query!(
            "/*cp:builder_project_tz*/ SELECT timezone, timezone_next, timezone_switch_at, timezone_floor_date, timezone_floor_day_start FROM public.project WHERE id = $1",
            project_id
        )
        .fetch_optional(&self.collector)
        .await?;
        let Some(row) = row else {
            return Err(BuilderError::Timezone("project row missing"));
        };
        // NULL only on a purged project (4-06 S19): nothing to build for it.
        let zone = parse_zone(
            row.timezone
                .as_deref()
                .ok_or(BuilderError::Timezone("project timezone missing"))?,
        )?;
        let pending = match (row.timezone_next, row.timezone_switch_at) {
            (Some(n), Some(at)) => Some((parse_zone(&n)?, at)),
            (None, None) => None,
            _ => {
                return Err(BuilderError::Timezone(
                    "timezone_next / timezone_switch_at inconsistent",
                ));
            }
        };
        if row.timezone_floor_date.is_some() != row.timezone_floor_day_start.is_some() {
            return Err(BuilderError::Timezone(
                "timezone_floor_date / timezone_floor_day_start inconsistent",
            ));
        }
        Ok(TimezoneHistory::from_control_plane(
            zone,
            row.timezone_floor_date,
            row.timezone_floor_day_start,
            pending,
        ))
    }

    async fn fetch_processed_until(&self) -> Result<DateTime<Utc>, BuilderError> {
        #[derive(Debug, clickhouse::Row, serde::Deserialize)]
        struct Row {
            #[serde(with = "clickhouse::serde::chrono::datetime64::micros")]
            processed_until: DateTime<Utc>,
        }
        let row = self
            .builder_ch
            // ch-lint: allow-no-project: ingest_checkpoint is the global pipeline watermark, no tenant column
            .query(
                "SELECT processed_until FROM metrilark.ingest_checkpoint \
                 WHERE stream = {stream:String} ORDER BY written_at DESC LIMIT 1",
            )
            .param("stream", self.stream.as_str())
            .fetch_optional::<Row>()
            .await
            .map_err(BuildChError::from)?;
        Ok(row
            .map(|r| r.processed_until)
            .unwrap_or_else(|| DateTime::<Utc>::MIN_UTC))
    }

    async fn checkpoint_source(&self) -> Result<SourceCursor, BuilderError> {
        let newest = stored::newest_checkpoint_source(&self.builder_ch, &self.stream).await?;
        Ok(newest.unwrap_or(SourceCursor {
            epoch: 1,
            txid: 0,
            seq: 0,
        }))
    }

    /// One page of dirty days whose marker does not cover their latest
    /// cursor, dated no later than `closed_through`, after the `after` key.
    async fn candidate_days(
        &self,
        closed_through: NaiveDate,
        after: Option<ProjectDay>,
    ) -> Result<Vec<ProjectDay>, BuilderError> {
        #[derive(Debug, clickhouse::Row, serde::Deserialize)]
        struct Row {
            #[serde(with = "clickhouse::serde::uuid")]
            project_id: Uuid,
            #[serde(with = "clickhouse::serde::uuid")]
            environment_id: Uuid,
            #[serde(with = "clickhouse::serde::chrono::date")]
            analytic_date: NaiveDate,
        }
        let after = after.unwrap_or(ProjectDay {
            project_id: Uuid::nil(),
            environment_id: Uuid::nil(),
            analytic_date: DateTime::<Utc>::UNIX_EPOCH.date_naive(),
        });
        let rows = self
            .builder_ch
            .query(CANDIDATE_DAYS)
            .param("closed_through", closed_through.to_string())
            .param("after_date", after.analytic_date.to_string())
            .param("after_project", after.project_id)
            .param("after_environment", after.environment_id)
            .param("metrics_v", CURRENT_METRICS_V)
            .param("page", CANDIDATE_PAGE)
            .fetch_all::<Row>()
            .await
            .map_err(BuildChError::from)?;
        Ok(rows
            .into_iter()
            .map(|r| ProjectDay {
                project_id: r.project_id,
                environment_id: r.environment_id,
                analytic_date: r.analytic_date,
            })
            .collect())
    }

    async fn raw_floor(&self, project_id: Uuid) -> Result<Option<NaiveDate>, BuilderError> {
        let row = sqlx::query!(
            "/*cp:builder_raw_floor*/ SELECT raw_floor_date FROM public.project WHERE id = $1",
            project_id
        )
        .fetch_optional(&self.collector)
        .await?;
        Ok(row.and_then(|row| row.raw_floor_date))
    }

    /// Upsert `frozen_day_digest` from current `agg_day` + dim hash.
    pub async fn write_freeze_digest(
        &self,
        day: ProjectDay,
        frozen_at: DateTime<Utc>,
    ) -> Result<bool, BuilderError> {
        let Some(totals) = self.fetch_agg_totals(day).await? else {
            return Ok(false);
        };
        let dim_rows = self.fetch_dim_rows(day).await?;
        let digest = freeze_digest(
            day.project_id,
            day.environment_id,
            day.analytic_date,
            super::plan::CURRENT_METRICS_V,
            totals,
            dim_hash_from_rows(dim_rows),
            frozen_at,
        );
        self.upsert_digest(&digest).await?;
        Ok(true)
    }

    async fn fetch_agg_totals(&self, day: ProjectDay) -> Result<Option<DayTotals>, BuilderError> {
        Ok(stored::agg_totals(&self.builder_ch, day).await?)
    }

    async fn fetch_dim_rows(
        &self,
        day: ProjectDay,
    ) -> Result<Vec<(String, String, u64)>, BuilderError> {
        Ok(stored::dim_rows(&self.builder_ch, day).await?)
    }

    async fn upsert_digest(&self, digest: &FrozenDayDigest) -> Result<(), BuilderError> {
        sqlx::query!(
            "/*cp:builder_digest_upsert*/ INSERT INTO public.frozen_day_digest (project_id,environment_id,analytic_date,metrics_v,visitors,visits,pageviews,events,dim_hash,frozen_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) ON CONFLICT (project_id,environment_id,analytic_date) DO UPDATE SET metrics_v=$4,visitors=$5,visits=$6,pageviews=$7,events=$8,dim_hash=$9,frozen_at=$10",
            digest.project_id,
            digest.environment_id,
            digest.analytic_date,
            digest.metrics_v as i16,
            digest.totals.visitors,
            digest.totals.visits,
            digest.totals.pageviews,
            digest.totals.events,
            digest.dim_hash.as_slice(),
            digest.frozen_at
        )
        .execute(&self.collector)
        .await?;
        Ok(())
    }

    async fn night_verify(
        &self,
        today: NaiveDate,
        registry: &crate::registry::RegistrySnapshot,
    ) -> Result<u64, BuilderError> {
        let (d1, random) = night_verify_dates(today);
        let mut mismatches = 0u64;
        for day in std::iter::once(d1).chain(random) {
            mismatches += self.verify_one_day(day, registry).await?;
        }
        Ok(mismatches)
    }

    async fn verify_one_day(
        &self,
        day: NaiveDate,
        registry: &crate::registry::RegistrySnapshot,
    ) -> Result<u64, BuilderError> {
        let stored_rows = stored::stored_agg_days(&self.builder_ch, day).await?;
        let mut mismatches = 0u64;
        for stored in stored_rows {
            let recomputed = ch::recompute_agg_day_snapshot(
                &self.builder_ch,
                ProjectDay {
                    project_id: stored.project_id,
                    environment_id: stored.environment_id,
                    analytic_date: day,
                },
                registry,
            )
            .await?;
            match compare_day(Some(&stored), recomputed.as_ref()) {
                VerifyOutcome::Match => {}
                other => {
                    mismatches += 1;
                    metrics::counter!(
                        "agg_day_verify_mismatch_total",
                        "code" => AGG_DAY_VERIFY_MISMATCH_CODE
                    )
                    .increment(1);
                    warn!(
                        target: "metrilark_processing::builder",
                        code = AGG_DAY_VERIFY_MISMATCH_CODE,
                        ?other,
                        "night agg_day verify mismatch"
                    );
                }
            }
        }
        Ok(mismatches)
    }

    /// Explicit freeze for tests / restore command path.
    pub async fn freeze_day(
        &self,
        day: ProjectDay,
        at: DateTime<Utc>,
    ) -> Result<bool, BuilderError> {
        self.write_freeze_digest(day, at).await
    }
}

fn start_series_once(started: &AtomicBool, now: DateTime<Utc>) {
    if !started.swap(true, Ordering::SeqCst) {
        metrics::gauge!(CAUGHT_UP_GAUGE).set(now.timestamp() as f64);
    }
}

fn publish_caught_up(counts: &BuilderCounts, ordinary_pass: bool, now: DateTime<Utc>) {
    if ordinary_pass && counts.is_caught_up() {
        metrics::gauge!(CAUGHT_UP_GAUGE).set(now.timestamp() as f64);
    }
}

fn parse_zone(name: &str) -> Result<Tz, BuilderError> {
    project_timezone(name).map_err(|_| BuilderError::Timezone("unparseable project timezone"))
}

/// Local smoke: builder client refuses ALTER DELETE on raw (Дополнение 3-01).
pub async fn smoke_builder_no_raw_delete(client: &Client) -> Result<(), BuilderError> {
    if !ch::builder_lacks_raw_alter_delete(client).await? {
        error!(
            target: "metrilark_processing::builder",
            code = "builder_raw_alter_delete_unexpected",
            "builder unexpectedly allowed ALTER DELETE on raw"
        );
        return Err(BuilderError::ClickHouse(BuildChError::Invariant(
            "builder must not ALTER DELETE raw",
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests;

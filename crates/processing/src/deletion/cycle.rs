//! The worker's deletion cycle (4-06 S21, ADR-0007 п. 13): once a minute the
//! runner and the mutation queue share one turn of the processing leader
//! session, so the copy outbox is drained, jobs are fenced and mutations go
//! out only while this process leads. The day builder rebuilds the days the
//! queue asked for after the turn ends: it takes the same lock per day and
//! would wait for itself inside. The staging floor's nightly move (4-07 S20)
//! rides along on the same `maint` client.
use super::ch::MaintClient;
use super::ch::queue::{MutationQueue, QueueReport};
use super::ch::retention::Floors;
use super::runner::{Runner, TickReport};
use crate::builder::{BuilderCounts, DayBuilder};
use crate::journal::LeaderSession;
use crate::staging_floor::NightlyStagingFloor;
use chrono::{DateTime, Utc};
use metrilark_storage::deletion_runner::floors::floors;
use metrilark_storage::staging_floor::FloorSeen;
use std::sync::Arc;
use uuid::Uuid;

/// What one cycle did. Every part runs even when an earlier one failed; the
/// worker logs `alerts` and `failures` by code.
#[derive(Debug, Default)]
pub struct CycleReport {
    pub runner: Option<TickReport>,
    pub queue: Option<QueueReport>,
    pub rebuilt: Option<BuilderCounts>,
    pub staging_floor: Option<FloorSeen>,
    /// Stable codes of the parts that failed this cycle.
    pub failures: Vec<&'static str>,
}

impl CycleReport {
    /// The runner's alert codes, with the job each concerns.
    pub fn alerts(&self) -> &[(&'static str, Option<Uuid>)] {
        self.runner
            .as_ref()
            .map_or(&[], |runner| runner.alerts.as_slice())
    }
}

pub struct DeletionCycle {
    runner: Runner<MaintClient>,
    queue: Arc<MutationQueue>,
    leader: LeaderSession,
    builder: DayBuilder,
    /// The `cp_deletion_runner` pool: the 3-01 floors of trial retention.
    cp: sqlx::PgPool,
    staging_floor: NightlyStagingFloor,
}

impl std::fmt::Debug for DeletionCycle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeletionCycle").finish_non_exhaustive()
    }
}

/// The parts of a cycle; the queue is the one the ClickHouse step fills.
pub struct CycleParts {
    pub runner: Runner<MaintClient>,
    pub queue: Arc<MutationQueue>,
    pub leader: LeaderSession,
    pub builder: DayBuilder,
    pub cp: sqlx::PgPool,
}

impl std::fmt::Debug for CycleParts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CycleParts").finish_non_exhaustive()
    }
}

impl DeletionCycle {
    pub fn new(parts: CycleParts) -> Self {
        let staging_floor = NightlyStagingFloor::new(parts.queue.client().clone());
        Self {
            runner: parts.runner,
            queue: parts.queue,
            leader: parts.leader,
            builder: parts.builder,
            cp: parts.cp,
            staging_floor,
        }
    }

    /// One cycle; `now` is the worker's clock (windows, retry waits).
    pub async fn tick(&self, now: DateTime<Utc>) -> CycleReport {
        let mut report = CycleReport::default();
        self.leader_turn(now, &mut report).await;
        self.rebuild(now, &mut report).await;
        match self.staging_floor.run_due(now).await {
            Ok(seen) => report.staging_floor = seen,
            Err(error) => report.failures.push(error.code()),
        }
        report
    }

    /// Runner, then queue, on one turn; a failure ends the session, whose
    /// state is then unknown, and the next turn opens a new one.
    async fn leader_turn(&self, now: DateTime<Utc>, report: &mut CycleReport) {
        let Ok(mut turn) = self.leader.turn().await else {
            report.failures.push("deletion_runner_journal");
            return;
        };
        let tick = match self.runner.tick(&mut turn, now).await {
            Ok(tick) => tick,
            Err(error) => {
                report.failures.push(error.code());
                turn.discard();
                return;
            }
        };
        // A pause stops the mutations too; another leader issues its own.
        let skip_queue = tick.paused || tick.contended;
        report.runner = Some(tick);
        if skip_queue {
            return;
        }
        let floors = self.floors(report).await;
        match self.queue.tick(&mut turn, &floors, now).await {
            Ok(queue) => report.queue = Some(queue),
            Err(error) => {
                report.failures.push(error.code());
                turn.discard();
            }
        }
    }

    /// Without the floors only trial retention waits; deletions go on.
    async fn floors(&self, report: &mut CycleReport) -> Vec<Floors> {
        match floors(&self.cp).await {
            Ok(rows) => rows
                .into_iter()
                .map(|row| Floors {
                    project: row.project_id,
                    raw: row.raw_floor_date,
                    agg: row.agg_floor_date,
                })
                .collect(),
            Err(error) => {
                report.failures.push(error.code());
                Vec::new()
            }
        }
    }

    /// A failed rebuild loses nothing: the queue finds the same days in
    /// ClickHouse again next cycle.
    async fn rebuild(&self, now: DateTime<Utc>, report: &mut CycleReport) {
        let days = self.queue.take_rebuild();
        if days.is_empty() {
            return;
        }
        match self.builder.rebuild_explicit(&days, now).await {
            Ok(counts) => report.rebuilt = Some(counts),
            Err(_) => report.failures.push("deletion_rebuild_failed"),
        }
    }
}

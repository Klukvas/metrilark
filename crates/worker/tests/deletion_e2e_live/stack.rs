//! The worker's deletion cycle, wired as `crates/worker/src/deletion.rs`
//! wires it, on owned stores: a fresh control plane from the shared
//! template, a clone of the migrated journal, the environment's ClickHouse
//! under `maint` (with `journal_schema.py --live-only deletion-e2e`, a
//! throwaway one with the test-only `clickhouse_fast_parts.xml`), and the
//! copy and the exports bucket in memory. Between cycles the
//! stack does what the worker's other loops would have done by the next
//! minute: the journal cursor passed every registry entry, and the builder
//! finished a cycle.
use crate::control::{environment, progress, registry_head};
use crate::fakes::Bucket;
use crate::fixture::Database;
use crate::journal::{Entity, World};
use crate::lifecycle::Org;
use crate::runner_support::{Memory, runner_pool};
use crate::support::maint;
use chrono::{DateTime, Duration, Timelike, Utc};
use metrilark_core::config::Settings;
use metrilark_processing::deletion::ch::MaintClient;
use metrilark_processing::deletion::ch::queue::MutationQueue;
use metrilark_processing::deletion::ch::step::ClickHousePurge;
use metrilark_processing::deletion::cycle::{CycleParts, CycleReport, DeletionCycle};
use metrilark_processing::deletion::journal::JournalPurge;
use metrilark_processing::deletion::purge::{ControlPlanePurge, ExportsPurge};
use metrilark_processing::deletion::runner::Runner;
use metrilark_processing::deletion::steps::Step;
use metrilark_processing::deletion::verify::journal::JournalMaint;
use metrilark_processing::deletion::verify::{BuilderCycles, Verification};
use metrilark_processing::{DayBuilder, LeaderSession};
use sqlx::{Executor, PgPool};
use std::sync::Arc;
use uuid::Uuid;

/// The zombie-INSERT wait; production waits `ZOMBIE_WAIT` (2 min).
const ZOMBIE_WAIT: std::time::Duration = std::time::Duration::from_secs(1);
/// Real time between cycles, for ClickHouse to finish a mutation.
const PAUSE: std::time::Duration = std::time::Duration::from_secs(1);
/// A maintenance window is two hours of one-minute cycles.
const WINDOW_CYCLES: i64 = 120;

pub struct Stack {
    pub database: Database,
    pub world: World,
    pub copy: Arc<Memory>,
    pub bucket: Arc<Bucket>,
    pub maint: MaintClient,
    cycles: Arc<BuilderCycles>,
    cycle: DeletionCycle,
    leader: LeaderSession,
}

impl Stack {
    pub async fn open() -> Self {
        let database = Database::new().await;
        let world = World::open().await;
        let maint = maint().await;
        let settings = Settings::load().expect("settings");
        let cp = runner_pool(&database.admin).await;
        let journal = World::pool("journal_maint").await;
        let leader = LeaderSession::new(World::pool("worker_reader").await);
        let builder = DayBuilder::new(
            metrilark_storage::clickhouse::client_with_timeouts_named(
                &settings.clickhouse_builder,
                "clickhouse_builder",
                None,
            )
            .expect("clickhouse_builder"),
            role_pool(&database.admin, "cp_collector").await,
            leader.clone(),
            settings.processing.stream.clone(),
        );
        let copy = Arc::new(Memory::default());
        let bucket = Arc::new(Bucket::default());
        let queue = Arc::new(MutationQueue::new(maint.clone(), ZOMBIE_WAIT));
        let cycles = Arc::new(BuilderCycles::default());
        let steps: Vec<Box<dyn Step>> = vec![
            Box::new(JournalPurge::new(cp.clone(), journal.clone())),
            Box::new(ExportsPurge::new(cp.clone(), bucket.clone())),
            Box::new(ClickHousePurge::new(queue.clone())),
            Box::new(ControlPlanePurge::new(cp.clone())),
        ];
        let verifier = Verification::new(
            cp.clone(),
            maint.clone(),
            Box::new(JournalMaint::new(journal)),
            bucket.clone(),
            cycles.clone(),
        );
        let runner = Runner::new(
            cp.clone(),
            copy.clone(),
            maint.clone(),
            steps,
            Box::new(verifier),
        );
        let cycle = DeletionCycle::new(CycleParts {
            runner,
            queue,
            leader: leader.clone(),
            builder,
            cp,
        });
        Self {
            database,
            world,
            copy,
            bucket,
            maint,
            cycles,
            cycle,
            leader,
        }
    }

    /// The processor's pass over the whole journal, on the worker's leader
    /// session: after the runner's first cycle it holds (10601, 1), as in
    /// the worker, where processing and deletion share that session.
    pub async fn replay(&self) {
        let mut turn = self.leader.turn().await.expect("leader session");
        self.world.process_all_on(turn.connection()).await;
    }

    pub fn db(&self) -> &PgPool {
        &self.database.admin
    }

    /// The seeded project as the journal fixture names it.
    pub async fn entity(&self, org: Org, project: Uuid) -> Entity {
        Entity {
            organization_id: org.id,
            project_id: project,
            environment_id: environment(self.db(), project).await,
        }
    }

    /// One cycle at `now`, then the other loops' minute.
    pub async fn tick(&self, now: DateTime<Utc>) -> CycleReport {
        self.world
            .cursor_registry_at(registry_head(self.db()).await)
            .await;
        let report = self.cycle.tick(now).await;
        assert!(report.failures.is_empty(), "cycle at {now}: {report:?}");
        assert!(report.alerts().is_empty(), "cycle at {now}: {report:?}");
        self.cycles
            .finished(self.maint.now().await.expect("clickhouse clock"));
        report
    }

    /// Cycles a minute apart from the start of the next window until the
    /// job is in `state`; the minute it got there. Panics at the window's end.
    pub async fn until(&self, job: Uuid, state: &str) -> DateTime<Utc> {
        let start = next_window();
        for minute in 0..WINDOW_CYCLES {
            let now = start + Duration::minutes(minute);
            self.tick(now).await;
            if crate::seed::state(self.db(), job).await == state {
                return now;
            }
            tokio::time::sleep(PAUSE).await;
        }
        let (state, attempts, last_error, acked) = progress(self.db(), job).await;
        let last = self
            .cycle
            .tick(start + Duration::minutes(WINDOW_CYCLES))
            .await;
        panic!(
            "job {job} is {state} after the window (attempts {attempts}, last_error {last_error:?}, \
             fence acked {acked}); one more cycle: {last:?}"
        );
    }
}

/// 01:00 or 10:00 UTC, whichever comes first after now (ADR-0007 п. 8).
pub fn next_window() -> DateTime<Utc> {
    let now = Utc::now();
    let today = now
        .with_minute(0)
        .and_then(|at| at.with_second(0))
        .and_then(|at| at.with_nanosecond(0))
        .expect("hour");
    (0..48)
        .map(|hours| today + Duration::hours(hours))
        .find(|at| at > &now && matches!(at.hour(), 1 | 10))
        .expect("a window within two days")
}

/// A pool whose `session_user` is `role`, as each service logs in.
async fn role_pool(admin: &PgPool, role: &'static str) -> PgPool {
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .after_connect(move |connection, _| {
            Box::pin(async move {
                connection
                    .execute(sqlx::AssertSqlSafe(format!(
                        "SET SESSION AUTHORIZATION {role}"
                    )))
                    .await
                    .map(|_| ())
            })
        })
        .connect_with((*admin.connect_options()).clone())
        .await
        .unwrap_or_else(|error| panic!("{role} pool: {error}"))
}

//! The runner against a migrated control plane (the shared template of the
//! storage fixtures) with an in-memory copy, a journal side whose lock and
//! cursor the test sets, and steps that count their runs.

use chrono::{DateTime, Utc};
use metrilark_processing::deletion::ack::{AckClock, JournalSide};
use metrilark_processing::deletion::ch::MaintError;
use metrilark_processing::deletion::runner::{Runner, TickReport};
use metrilark_processing::deletion::steps::{
    Step, StepError, StepFuture, StepOutcome, Verdict, Verifier,
};
use metrilark_processing::journal::LeaderError;
use metrilark_storage::deletion_runner::jobs::OpenJob;
use metrilark_storage::lifecycle_copy::{
    CopyError, CopyEvent, CopyPrefix, CopyStore, GetFuture, LifecycleCopy, ListFuture, PutFuture,
};
use sqlx::{Executor, PgPool};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// The moment the fake ack clock answers.
pub fn ack_moment() -> DateTime<Utc> {
    DateTime::from_timestamp(1_797_400_000, 0).expect("moment")
}

/// The copy in memory; `refuse_registry` makes `registry/` PUTs fail.
#[derive(Debug, Default)]
pub struct Memory {
    objects: Mutex<BTreeMap<String, Vec<u8>>>,
    puts: AtomicUsize,
    pub refuse_registry: AtomicBool,
}

impl Memory {
    pub fn puts(&self) -> usize {
        self.puts.load(Ordering::SeqCst)
    }

    pub fn keys(&self) -> Vec<String> {
        self.objects
            .lock()
            .expect("objects")
            .keys()
            .cloned()
            .collect()
    }

    pub fn insert(&self, key: String, body: Vec<u8>) {
        self.objects.lock().expect("objects").insert(key, body);
    }
}

impl LifecycleCopy for Memory {
    fn put<'a>(&'a self, key: &'a str, body: Vec<u8>) -> PutFuture<'a> {
        self.put_new(key, body)
    }
}

impl CopyStore for Memory {
    fn put_new<'a>(&'a self, key: &'a str, body: Vec<u8>) -> PutFuture<'a> {
        Box::pin(async move {
            if key.starts_with("registry/") && self.refuse_registry.load(Ordering::SeqCst) {
                return Err(CopyError::Unreachable);
            }
            self.puts.fetch_add(1, Ordering::SeqCst);
            self.insert(key.to_owned(), body);
            Ok(())
        })
    }
    fn get<'a>(&'a self, key: &'a str) -> GetFuture<'a> {
        Box::pin(async move { Ok(self.objects.lock().expect("objects").get(key).cloned()) })
    }
    fn list(&self, prefix: CopyPrefix) -> ListFuture<'_> {
        Box::pin(async move {
            Ok(self
                .keys()
                .into_iter()
                .filter(|key| key.starts_with(prefix.as_str()))
                .collect())
        })
    }
}

/// The journal side: whether this process leads, and the cursor's number.
pub struct Journal {
    pub leads: bool,
    pub cursor: i64,
}

impl JournalSide for Journal {
    async fn lead(&mut self) -> Result<bool, LeaderError> {
        Ok(self.leads)
    }
    async fn cursor_registry_seq(&mut self) -> Result<i64, LeaderError> {
        Ok(self.cursor)
    }
}

pub struct Clock;

impl AckClock for Clock {
    async fn now(&self) -> Result<DateTime<Utc>, MaintError> {
        Ok(ack_moment())
    }
}

/// Counts runs and the work actually done: the work happens once.
#[derive(Default)]
pub struct Counters {
    pub runs: AtomicUsize,
    pub effects: AtomicUsize,
    /// Fail this many runs before succeeding.
    pub failures_left: AtomicUsize,
}

pub struct Counted {
    pub name: &'static str,
    pub counters: Arc<Counters>,
}

impl Step for Counted {
    fn name(&self) -> &'static str {
        self.name
    }
    fn applies(&self, _job: &OpenJob) -> bool {
        true
    }
    fn run<'a>(&'a self, _job: &'a OpenJob) -> StepFuture<'a, StepOutcome> {
        Box::pin(async move {
            self.counters.runs.fetch_add(1, Ordering::SeqCst);
            let failing = self.counters.failures_left.load(Ordering::SeqCst);
            if failing > 0 {
                self.counters
                    .failures_left
                    .store(failing - 1, Ordering::SeqCst);
                return Err(StepError {
                    code: "fixture_step_unavailable",
                });
            }
            // Idempotent: the work is done once, later runs only see it done.
            let _ =
                self.counters
                    .effects
                    .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst);
            Ok(StepOutcome::Done)
        })
    }
}

pub struct NotYet;

impl Verifier for NotYet {
    fn verify<'a>(&'a self, _job: &'a OpenJob) -> StepFuture<'a, Verdict> {
        Box::pin(async { Ok(Verdict::Pending) })
    }
}

/// A pool whose `session_user` is the runner, as in production.
pub async fn runner_pool(admin: &PgPool) -> PgPool {
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .after_connect(|connection, _| {
            Box::pin(async move {
                connection
                    .execute("SET SESSION AUTHORIZATION cp_deletion_runner")
                    .await
                    .map(|_| ())
            })
        })
        .connect_with((*admin.connect_options()).clone())
        .await
        .expect("runner pool")
}

pub async fn runner(
    admin: &PgPool,
    store: Arc<Memory>,
    steps: Vec<Box<dyn Step>>,
) -> Runner<Clock> {
    Runner::new(
        runner_pool(admin).await,
        store,
        Clock,
        steps,
        Box::new(NotYet),
    )
}

pub async fn tick(runner: &Runner<Clock>, journal: &mut Journal) -> TickReport {
    runner.tick(journal, Utc::now()).await.expect("tick")
}

pub fn alerted(report: &TickReport, code: &str, job: Uuid) -> bool {
    report.alerts.contains(&(code, Some(job)))
}

/// A `cancelled` whose PUT landed while its COMMIT did not: its number is
/// burned in the control plane and its object sits in the copy.
pub async fn cancel_only_in_copy(db: &PgPool, store: &Memory, job: Uuid, at: DateTime<Utc>) -> i64 {
    let (seq, kind, target): (i64, String, Uuid) = sqlx::query_as(
        "SELECT nextval('public.lifecycle_seq'),kind,COALESCE(project_id,organization_id) FROM public.deletion_job WHERE id=$1",
    )
    .bind(job)
    .fetch_one(db)
    .await
    .expect("burned number");
    let event = CopyEvent {
        lifecycle_seq: seq,
        deletion_job_id: Some(job),
        target_kind: kind,
        target_id: target,
        event: "cancelled".into(),
        at,
    };
    store.insert(event.key(), event.body());
    seq
}

/// The job's `scheduled` never reached the copy: its outbox row is gone.
pub async fn lose_scheduled_copy(db: &PgPool, job: Uuid) {
    sqlx::query(
        "DELETE FROM public.registry_copy_outbox WHERE lifecycle_seq=(SELECT lifecycle_seq FROM public.deletion_job WHERE id=$1)",
    )
    .bind(job)
    .execute(db)
    .await
    .expect("lose the copy row");
}

pub async fn job_row(
    db: &PgPool,
    job: Uuid,
) -> (String, i64, Option<DateTime<Utc>>, i32, Option<String>) {
    sqlx::query_as(
        "SELECT state,lifecycle_seq,fence_acked_at,attempts,last_error FROM public.deletion_job WHERE id=$1",
    )
    .bind(job)
    .fetch_one(db)
    .await
    .expect("job row")
}

/// The stored moment of the job's last failed step.
pub async fn last_failed_at(db: &PgPool, job: Uuid) -> Option<DateTime<Utc>> {
    sqlx::query_scalar("SELECT last_failed_at FROM public.deletion_job WHERE id=$1")
        .bind(job)
        .fetch_one(db)
        .await
        .expect("last failure")
}

pub async fn outbox_rows(db: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM public.registry_copy_outbox")
        .fetch_one(db)
        .await
        .expect("outbox")
}

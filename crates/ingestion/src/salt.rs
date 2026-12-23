//! Salt rotator (ADR-0005 §3). One advisory lock, no read of `salt` or
//! `maintenance_pause`. A zone's next local date is inserted only inside the
//! hour before it starts. A row is deleted once its usage window has ended,
//! then the table is vacuumed.
#![expect(
    clippy::manual_async_fn,
    reason = "an `async fn` over `Acquire` is not general enough for a spawned job (sqlx issue 1015)"
)]
use crate::time::local_day_start;
use chrono::{DateTime, Duration, NaiveDate, NaiveTime, Utc};
use chrono_tz::Tz;
use sqlx::Acquire;
use sqlx::PgPool;
use sqlx::Row as _;
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;

// Advisory key 2_020_511 is fixed inside public.salt_leader_try/release
// (migration 202612060001); product code calls those wrappers only.
/// The next local date is created no earlier than this before it starts.
const CREATE_LEAD: Duration = Duration::hours(1);
/// Instances may disagree on the time by this much, so a salt is used that
/// long past the end of its date.
const USAGE_SLACK: Duration = Duration::minutes(5);
/// A row must be gone within this time after its usage window ends
/// (ADR-0005 §3, «Уничтожение»). The overdue gauge counts from here.
const DESTROY_GRACE: Duration = Duration::hours(1);
/// A cycle that takes longer is abandoned and reported. Shorter than the
/// rotator's period, so a stuck statement cannot hide behind the next tick.
const CYCLE_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);
/// `relpersistence` of an UNLOGGED table. The column is `"char"`: one byte.
const UNLOGGED: i8 = b'u' as i8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaltPlan {
    pub insert: Vec<(String, NaiveDate)>,
    pub delete: Vec<(String, NaiveDate)>,
}

/// A cycle that ran to its end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CycleOutcome {
    /// This instance held the lock and applied the plan.
    Rotated { inserted: u64, deleted: u64 },
    /// The other instance holds the lock; this one only observed the table.
    Standby,
}

/// Why a cycle did not run to its end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Connect,
    PersistenceCheck,
    /// The table is not UNLOGGED, so salts reach WAL, replicas and backups
    /// (ADR-0008 §5). Nothing was created; due rows were still deleted.
    NotUnlogged,
    Lock,
    Read,
    Insert,
    Delete,
    Vacuum,
    Unlock,
    Timeout,
}

impl Reason {
    /// The closed `reason` of the log line and of the failure counter.
    pub fn code(self) -> &'static str {
        match self {
            Self::Connect => "connect",
            Self::PersistenceCheck => "persistence_check",
            Self::NotUnlogged => "not_unlogged",
            Self::Lock => "lock",
            Self::Read => "read",
            Self::Insert => "insert",
            Self::Delete => "delete",
            Self::Vacuum => "vacuum",
            Self::Unlock => "unlock",
            Self::Timeout => "timeout",
        }
    }
}

/// A cycle that did not run to its end. Every one is reported: a rotator
/// that stops deleting breaks the promise that a salt does not outlive its day.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CycleError {
    pub reason: Reason,
    /// What PostgreSQL answered, when it was PostgreSQL that refused.
    pub sqlstate: Option<String>,
}

impl From<Reason> for CycleError {
    fn from(reason: Reason) -> Self {
        Self {
            reason,
            sqlstate: None,
        }
    }
}

fn failed(reason: Reason) -> impl Fn(sqlx::Error) -> CycleError {
    move |error| CycleError {
        reason,
        sqlstate: error
            .as_database_error()
            .and_then(|error| error.code())
            .map(|code| code.into_owned()),
    }
}

/// Whether a `pg_class.relpersistence` value read as `i8` is UNLOGGED.
pub(crate) fn unlogged_persistence(persistence: i8) -> bool {
    persistence == UNLOGGED
}

pub fn now() -> DateTime<Utc> {
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(fixed) = clock().lock().expect("salt clock").as_ref() {
        return *fixed;
    }
    Utc::now()
}

#[cfg(any(test, feature = "test-hooks"))]
pub fn set_clock(fixed: Option<DateTime<Utc>>) {
    *clock().lock().expect("salt clock") = fixed;
}

#[cfg(any(test, feature = "test-hooks"))]
fn clock() -> &'static std::sync::Mutex<Option<DateTime<Utc>>> {
    use std::sync::{Mutex, OnceLock};
    static CLOCK: OnceLock<Mutex<Option<DateTime<Utc>>>> = OnceLock::new();
    CLOCK.get_or_init(|| Mutex::new(None))
}

/// When the salt of (`zone`, `date`) stops being used: the start of the next
/// local date plus the clock slack. The start is the one ingestion uses for
/// the analytic day, so a salt is never deleted while it is still in use.
///
/// A zone this build cannot parse, or a date its zone skipped altogether,
/// still gets an end: the latest instant at which any zone finishes that
/// date (UTC−12). Such a row is then deleted late rather than never.
fn usage_end(zone: &str, date: NaiveDate) -> DateTime<Utc> {
    let next = date.succ_opt().unwrap_or(date);
    let start = zone
        .parse::<Tz>()
        .ok()
        .and_then(|tz| local_day_start(next, tz));
    let latest = next.and_time(NaiveTime::MIN).and_utc() + Duration::hours(12);
    start.unwrap_or(latest) + USAGE_SLACK
}

/// `insert` is the next local date when it starts within an hour.
/// `delete` waits until that zone's next local date has started, plus five
/// minutes. A floor can start using the date before its local midnight, and a
/// westward zone makes the date longer than 25 UTC hours; both still end
/// at the start of the next local date, so the row is not deleted on a
/// UTC+24h clock. Where the clocks jump across midnight the date starts at
/// the jump: it has no 00:00 to wait for.
pub fn plan(
    now: DateTime<Utc>,
    zones: &BTreeSet<String>,
    rows: &[(String, NaiveDate)],
) -> SaltPlan {
    let insert = zones
        .iter()
        .filter_map(|zone| {
            let tz = zone.parse::<Tz>().ok()?;
            let tomorrow = now.with_timezone(&tz).date_naive().succ_opt()?;
            let lead = local_day_start(tomorrow, tz)? - now;
            let due = lead > Duration::zero() && lead <= CREATE_LEAD;
            let stored = rows.iter().any(|row| row.0 == *zone && row.1 == tomorrow);
            (due && !stored).then(|| (zone.clone(), tomorrow))
        })
        .collect();
    let delete = rows
        .iter()
        .filter(|(zone, date)| now >= usage_end(zone, *date))
        .cloned()
        .collect();
    SaltPlan { insert, delete }
}

/// How long the stalest of `rows` has outlived its destruction deadline;
/// zero when none has.
pub fn overdue(now: DateTime<Utc>, rows: &[(String, NaiveDate)]) -> Duration {
    rows.iter()
        .map(|(zone, date)| now - (usage_end(zone, *date) + DESTROY_GRACE))
        .max()
        .map_or_else(Duration::zero, |late| late.max(Duration::zero()))
}

/// When the salts stored for the zones stop covering their local dates: the
/// earliest, over the zones, of the start of the date after the latest stored
/// one. A rule fires when this is less than half an hour away, which is
/// tomorrow's salt still missing. `None` while the table holds no usable zone.
fn coverage_end(rows: &[(String, NaiveDate)]) -> Option<DateTime<Utc>> {
    let mut latest: BTreeMap<&str, NaiveDate> = BTreeMap::new();
    for (zone, date) in rows {
        let entry = latest.entry(zone).or_insert(*date);
        *entry = (*entry).max(*date);
    }
    latest
        .into_iter()
        .filter_map(|(zone, date)| {
            let tz = zone.parse::<Tz>().ok()?;
            local_day_start(date.succ_opt()?, tz)
        })
        .min()
}

/// What this process knows about the table between its cycles.
#[derive(Debug, Default)]
struct Memory {
    /// The rows the table held when it was last read. A cycle that cannot
    /// reach the database still reports how overdue these have become.
    seen: Vec<(String, NaiveDate)>,
    /// When that was. Until the first read there is nothing to report: a
    /// zero would claim that no row is overdue.
    read_at: Option<DateTime<Utc>>,
}

impl Memory {
    fn read(&mut self, rows: Vec<(String, NaiveDate)>, now: DateTime<Utc>) {
        self.seen = rows;
        self.read_at = Some(now);
    }
}

/// The salt rotator of one process.
#[derive(Debug)]
pub struct Rotator {
    pool: PgPool,
    limit: std::time::Duration,
    memory: Memory,
}

impl Rotator {
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            limit: CYCLE_LIMIT,
            memory: Memory::default(),
        }
    }

    #[cfg(test)]
    fn with_limit(mut self, limit: std::time::Duration) -> Self {
        self.limit = limit;
        self
    }

    /// One cycle. Counts its result; the caller logs a failure.
    pub async fn cycle(&mut self) -> Result<CycleOutcome, CycleError> {
        let now = now();
        let run = run(&self.pool, now, &mut self.memory);
        let outcome = match tokio::time::timeout(self.limit, run).await {
            Ok(outcome) => outcome,
            // The abandoned cycle drops its session, which closes it.
            Err(_) => Err(Reason::Timeout.into()),
        };
        self.count(&outcome, now);
        outcome
    }

    fn count(&self, outcome: &Result<CycleOutcome, CycleError>, now: DateTime<Utc>) {
        let result = match outcome {
            Ok(CycleOutcome::Rotated { .. }) => "rotated",
            Ok(CycleOutcome::Standby) => "standby",
            Err(_) => "failed",
        };
        metrics::counter!("salt_rotator_cycles_total", "result" => result).increment(1);
        match outcome {
            Ok(CycleOutcome::Rotated { .. }) => {
                metrics::gauge!("salt_rotator_last_rotation_timestamp_seconds")
                    .set(now.timestamp() as f64);
            }
            Ok(CycleOutcome::Standby) => {}
            Err(error) => {
                let reason = error.reason.code();
                metrics::counter!("salt_rotator_failures_total", "reason" => reason).increment(1);
            }
        }
        if let Some(read_at) = self.memory.read_at {
            // The age of what was last seen, with when it was seen: a reader
            // that lost the database extrapolates, and the alert can tell.
            let late = overdue(now, &self.memory.seen);
            metrics::gauge!("visitor_salt_overdue_seconds").set(late.num_seconds() as f64);
            metrics::gauge!("salt_rotator_last_read_timestamp_seconds")
                .set(read_at.timestamp() as f64);
            // Zero: no zone to cover, so a rule must ignore it.
            metrics::gauge!("salt_rotator_next_salt_ready_timestamp_seconds")
                .set(coverage_end(&self.memory.seen).map_or(0.0, |end| end.timestamp() as f64));
        }
    }
}

// The helpers below take the session as `Acquire`: the SQL source boundary
// (scripts/ci/cp_source_checks.py) lets this module name no connection type.
// They spell their `Send` future out, the way the sqlx documentation of
// `Acquire` shows: a plain `async fn` over it does not compile into a job.

async fn run(
    pool: &PgPool,
    now: DateTime<Utc>,
    memory: &mut Memory,
) -> Result<CycleOutcome, CycleError> {
    let mut session = pool.acquire().await.map_err(failed(Reason::Connect))?;
    // The advisory lock belongs to this session, not to a query. Returned to
    // the pool with the lock still held, the session would keep every later
    // cycle on both nodes out of it. So it never goes back: closing it frees
    // the lock on every path, a failed or abandoned cycle included.
    session.close_on_drop();
    let unlogged = is_unlogged(&mut session).await?;
    let outcome = if try_lock(&mut session).await? {
        let rotated = rotate(&mut session, now, unlogged, memory).await;
        let unlocked = unlock(&mut session).await;
        let rotated = rotated?;
        unlocked?;
        rotated
    } else {
        // The lock is not needed to look. A standby that sees overdue rows
        // reports a leader that holds the lock and does not delete.
        memory.read(stored(&mut session).await?, now);
        CycleOutcome::Standby
    };
    if unlogged {
        Ok(outcome)
    } else {
        Err(Reason::NotUnlogged.into())
    }
}

fn is_unlogged<'a, 'c, A>(session: A) -> impl Future<Output = Result<bool, CycleError>> + Send + 'a
where
    A: Acquire<'c, Database = sqlx::Postgres> + Send + 'a,
{
    async move {
        let failed = failed(Reason::PersistenceCheck);
        let mut session = session.acquire().await.map_err(&failed)?;
        let row = sqlx::query("/*cp:salt_persistence*/ SELECT relpersistence FROM pg_catalog.pg_class WHERE relname=$1 AND relnamespace='public'::regnamespace")
            .bind("visitor_salt")
            .fetch_optional(&mut *session)
            .await
            .map_err(&failed)?
            .ok_or(Reason::PersistenceCheck)?;
        let persistence = row.try_get::<i8, _>(0).map_err(&failed)?;
        Ok(unlogged_persistence(persistence))
    }
}

fn try_lock<'a, 'c, A>(session: A) -> impl Future<Output = Result<bool, CycleError>> + Send + 'a
where
    A: Acquire<'c, Database = sqlx::Postgres> + Send + 'a,
{
    async move {
        let failed = failed(Reason::Lock);
        let mut session = session.acquire().await.map_err(&failed)?;
        let row = sqlx::query("/*cp:salt_lock*/ SELECT public.salt_leader_try() AS acquired")
            .fetch_one(&mut *session)
            .await
            .map_err(&failed)?;
        row.try_get::<bool, _>("acquired").map_err(&failed)
    }
}

fn unlock<'a, 'c, A>(session: A) -> impl Future<Output = Result<(), CycleError>> + Send + 'a
where
    A: Acquire<'c, Database = sqlx::Postgres> + Send + 'a,
{
    async move {
        let failed = failed(Reason::Unlock);
        let mut session = session.acquire().await.map_err(&failed)?;
        sqlx::query("/*cp:salt_unlock*/ SELECT public.salt_leader_release()")
            .execute(&mut *session)
            .await
            .map_err(&failed)?;
        Ok(())
    }
}

fn stored<'a, 'c, A>(
    session: A,
) -> impl Future<Output = Result<Vec<(String, NaiveDate)>, CycleError>> + Send + 'a
where
    A: Acquire<'c, Database = sqlx::Postgres> + Send + 'a,
{
    async move {
        let failed = failed(Reason::Read);
        let mut session = session.acquire().await.map_err(&failed)?;
        let rows = sqlx::query("/*cp:salt_rows*/ SELECT timezone,local_date,created_at FROM public.visitor_salt WHERE created_at IS NOT NULL")
            .fetch_all(&mut *session)
            .await
            .map_err(&failed)?;
        rows.iter()
            .map(|row| {
                let zone = row.try_get::<String, _>("timezone").map_err(&failed)?;
                let date = row.try_get::<NaiveDate, _>("local_date").map_err(&failed)?;
                Ok((zone, date))
            })
            .collect()
    }
}

/// Applies the plan under the lock. A table that is not UNLOGGED gets no new
/// salt, but what is due is still deleted: a delete writes no salt to WAL,
/// while a kept row reaches every later backup.
fn rotate<'a, 'c, A>(
    session: A,
    now: DateTime<Utc>,
    may_create: bool,
    memory: &'a mut Memory,
) -> impl Future<Output = Result<CycleOutcome, CycleError>> + Send + 'a
where
    A: Acquire<'c, Database = sqlx::Postgres> + Send + 'a,
{
    async move {
        let mut session = session.acquire().await.map_err(failed(Reason::Connect))?;
        // Until a delete below succeeds its row is what the table holds.
        memory.read(stored(&mut *session).await?, now);
        let zones: BTreeSet<String> = memory.seen.iter().map(|row| row.0.clone()).collect();
        let plan = plan(now, &zones, &memory.seen);
        let mut inserted = 0;
        for (zone, date) in plan.insert.iter().filter(|_| may_create) {
            inserted += sqlx::query("/*cp:salt_insert*/ INSERT INTO public.visitor_salt (timezone,local_date) VALUES ($1,$2) ON CONFLICT (timezone,local_date) DO NOTHING")
                .bind(zone)
                .bind(date)
                .execute(&mut *session)
                .await
                .map_err(failed(Reason::Insert))?
                .rows_affected();
        }
        if may_create {
            memory.seen.extend(plan.insert.iter().cloned());
        }
        let mut deleted = 0;
        for due in &plan.delete {
            deleted += sqlx::query("/*cp:salt_delete*/ DELETE FROM public.visitor_salt WHERE timezone=$1 AND local_date=$2")
                .bind(&due.0)
                .bind(due.1)
                .execute(&mut *session)
                .await
                .map_err(failed(Reason::Delete))?
                .rows_affected();
            memory.seen.retain(|row| row != due);
        }
        // Every cycle, not only after a delete: a deleted row keeps its salt
        // on the page until VACUUM, and the instance that deleted it may have
        // stopped before its own. The table holds a few hundred rows.
        sqlx::query("/*cp:salt_vacuum*/ VACUUM public.visitor_salt")
            .execute(&mut *session)
            .await
            .map_err(failed(Reason::Vacuum))?;
        Ok(CycleOutcome::Rotated { inserted, deleted })
    }
}

#[cfg(test)]
pub(crate) mod tests;

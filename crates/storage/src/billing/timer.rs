//! The subscription timer (4-04 S10, D-15): one task in every API process,
//! every five minutes, under a session advisory lock, so of several API
//! instances one passes at a time. It runs as `cp_api`, the only role with
//! `UPDATE unpaid_since` (ADR-0004 п. 2а), and does nothing while a
//! `maintenance_pause` row `billing_timers` or `all` exists (ADR-0008 п. 14).
//!
//! A pass reads every organization once, then opens one transaction per
//! organization that owes something, under its row lock: a `pending`
//! checkout past `expires_at` becomes `expired`, `unpaid_since` follows
//! `organization_billing_state`, and the day-60 letter goes to every owner
//! with `autodelete_warned_at` in the same transaction. Last, at most
//! [`AUTO_DELETIONS_PER_PASS`] due organizations are scheduled for deletion
//! by the system, each in its own transaction (`lifecycle_schedule` locks
//! the owners before the organization, so nothing is locked before it); the
//! function rechecks the cycle itself and refuses what is not due.
use super::checkout::expire_stale;
use crate::auth::{AuthError, transaction::Tx};
use crate::quota_notices::bounded;
use crate::tenancy::TenancyError;
use crate::tenancy::deletion::schedule_unpaid;
use crate::tenancy::letters::{self, Letter};
use crate::tenancy::orgs::billing_state;
use chrono::{DateTime, Utc};
use metrilark_billing::dates::auto_deletion_at;
use metrilark_billing::timers::{
    AUTO_DELETIONS_PER_PASS, AutoDeletionStep, BillingLabel, UnpaidFacts, auto_deletion_step,
    unpaid_since,
};
use metrilark_core::config::PostgresSettings;
use metrilark_identity::SessionKeys;
use sqlx::Connection;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use uuid::Uuid;

/// The task's session lock, beside the quota letters' one: negative keys
/// never meet the mail leases (first eight bytes of uuidv7 ids).
pub const TASK_LOCK: i64 = -0x2350_0000_0000_0002;

/// What one pass did, for the job's log line, its metric and tests.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TimerRun {
    /// Another instance held the task lock: this one did nothing.
    pub skipped: bool,
    /// A `maintenance_pause` row stopped the pass before any write.
    pub paused: bool,
    pub checkouts_expired: u64,
    /// Organizations whose `unpaid_since` changed.
    pub unpaid_marked: u64,
    /// Organizations that got the day-60 letter.
    pub warned: u64,
    /// Organizations the system scheduled for deletion.
    pub scheduled: u64,
    /// Due by the pass's read, refused by the function's recheck.
    pub not_due: u64,
    /// Due organizations left for the next pass (`metrilark_autodelete_deferred`).
    pub deferred: u64,
    /// Organizations whose transaction failed and rolled back this pass.
    pub failed: u64,
}

impl TimerRun {
    fn merged(self, other: Self) -> Self {
        Self {
            skipped: self.skipped || other.skipped,
            paused: self.paused || other.paused,
            checkouts_expired: self.checkouts_expired + other.checkouts_expired,
            unpaid_marked: self.unpaid_marked + other.unpaid_marked,
            warned: self.warned + other.warned,
            scheduled: self.scheduled + other.scheduled,
            not_due: self.not_due + other.not_due,
            deferred: self.deferred + other.deferred,
            failed: self.failed + other.failed,
        }
    }

    fn failed() -> Self {
        Self {
            failed: 1,
            ..Self::default()
        }
    }
}

#[derive(Clone)]
pub struct PgSubscriptionTimers {
    pool: sqlx::PgPool,
    keys: Arc<SessionKeys>,
}

impl std::fmt::Debug for PgSubscriptionTimers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgSubscriptionTimers")
            .finish_non_exhaustive()
    }
}

/// An organization's marks as the pass reads them.
#[derive(Debug, Clone, Copy)]
struct Marks {
    lifecycle_active: bool,
    created_at: DateTime<Utc>,
    trial_eligible: bool,
    trial_started_at: Option<DateTime<Utc>>,
    unpaid_since: Option<DateTime<Utc>>,
    data_kept_at: Option<DateTime<Utc>>,
    autodelete_warned_at: Option<DateTime<Utc>>,
}

/// What the view says of who may ingest.
#[derive(Debug, Clone, Copy)]
struct Labels {
    billing_state: BillingLabel,
    ingest_stops_at: Option<DateTime<Utc>>,
}

/// The organization's next `unpaid_since` and auto-deletion step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Owed {
    unpaid_since: Option<DateTime<Utc>>,
    step: AutoDeletionStep,
}

fn owed(marks: &Marks, labels: &Labels, now: DateTime<Utc>) -> Owed {
    let facts = UnpaidFacts {
        billing_state: labels.billing_state,
        ingest_stops_at: labels.ingest_stops_at,
        created_at: marks.created_at,
        trial_eligible: marks.trial_eligible,
        trial_started_at: marks.trial_started_at,
    };
    let unpaid = unpaid_since(&facts, now);
    let step = auto_deletion_step(unpaid, marks.data_kept_at, marks.autodelete_warned_at, now);
    Owed {
        unpaid_since: unpaid,
        step,
    }
}

/// What the read transaction found: whom to settle, whom to schedule.
#[derive(Debug, Default)]
struct Plan {
    settle: BTreeSet<Uuid>,
    /// Due for the system deletion, earliest due date first.
    due: Vec<(DateTime<Utc>, Uuid)>,
}

impl PgSubscriptionTimers {
    pub fn new(settings: &PostgresSettings, keys: Arc<SessionKeys>) -> Result<Self, AuthError> {
        if settings.user != "cp_api" {
            return Err(AuthError::InvalidInput);
        }
        // One session: it holds the lock and runs every transaction of a pass.
        let mut dedicated = settings.clone();
        dedicated.max_connections = 1;
        Ok(Self {
            pool: crate::postgres::lazy_pool(&dedicated, "control_db")
                .map_err(|_| AuthError::Unavailable)?,
            keys,
        })
    }

    /// One pass over every organization.
    pub async fn run(&self) -> Result<TimerRun, TenancyError> {
        self.pass(None).await
    }

    /// One pass that settles only `organizations`: live tests share their
    /// database with other suites' organizations and must leave them alone.
    #[cfg(feature = "test-hooks")]
    pub async fn run_for(&self, organizations: &[Uuid]) -> Result<TimerRun, TenancyError> {
        let scope: HashSet<Uuid> = organizations.iter().copied().collect();
        self.pass(Some(&scope)).await
    }

    async fn pass(&self, scope: Option<&HashSet<Uuid>>) -> Result<TimerRun, TenancyError> {
        // Detached: the connection closes on every return, error or task
        // cancellation, and the session lock goes with it, never back to a pool.
        let mut connection = self
            .pool
            .acquire()
            .await
            .map_err(TenancyError::db)?
            .detach();
        let acquired = sqlx::query!(
            "/*cp:billing_timer_task_lock*/ SELECT pg_try_advisory_lock($1) AS acquired",
            TASK_LOCK
        )
        .fetch_one(&mut connection)
        .await
        .map_err(TenancyError::db)?
        .acquired
        .unwrap_or(false);
        if !acquired {
            return Ok(TimerRun {
                skipped: true,
                ..TimerRun::default()
            });
        }
        let mut read = connection.begin().await.map_err(TenancyError::db)?;
        bounded(&mut read).await?;
        if paused(&mut read).await? {
            read.commit().await.map_err(TenancyError::db)?;
            return Ok(TimerRun {
                paused: true,
                ..TimerRun::default()
            });
        }
        let plan = read_plan(&mut read, scope).await?;
        read.commit().await.map_err(TenancyError::db)?;
        // A failed organization rolls back alone (its cause is already
        // logged) and is retried next pass; it never blocks the others.
        let mut run = TimerRun::default();
        for organization in plan.settle {
            let mut tx = connection.begin().await.map_err(TenancyError::db)?;
            bounded(&mut tx).await?;
            let done = self.settle(&mut tx, organization).await;
            run = run.merged(committed(tx, done).await);
        }
        let deferred = plan.due.len().saturating_sub(AUTO_DELETIONS_PER_PASS);
        run.deferred = u64::try_from(deferred).unwrap_or(u64::MAX);
        for (_, organization) in plan.due.into_iter().take(AUTO_DELETIONS_PER_PASS) {
            let mut tx = connection.begin().await.map_err(TenancyError::db)?;
            bounded(&mut tx).await?;
            let done = match schedule_unpaid(&mut tx, &self.keys, organization).await {
                Ok(()) => Ok(TimerRun {
                    scheduled: 1,
                    ..TimerRun::default()
                }),
                // The recheck refused: not due after all (a payment, a
                // pending checkout, a later letter). Not a failure.
                Err(TenancyError::InvalidLifecycleState) => Ok(TimerRun {
                    not_due: 1,
                    ..TimerRun::default()
                }),
                Err(error) => Err(error),
            };
            run = run.merged(committed(tx, done).await);
        }
        Ok(run)
    }

    /// One organization under its row lock, read again inside the lock.
    async fn settle(&self, tx: &mut Tx<'_>, organization: Uuid) -> Result<TimerRun, TenancyError> {
        let Some(marks) = locked_marks(tx, organization).await? else {
            return Ok(TimerRun::default());
        };
        let mut run = TimerRun {
            checkouts_expired: expire_stale(tx, organization).await?,
            ..TimerRun::default()
        };
        // A checkout expires in any state; the unpaid cycle is an active
        // organization's (deletion has its own letters).
        if !marks.lifecycle_active {
            return Ok(run);
        }
        let (view, now) = billing_state(tx, organization).await?;
        let labels = Labels {
            billing_state: BillingLabel::parse(&view.billing_state)
                .ok_or_else(crate::tenancy::orgs::stored)?,
            ingest_stops_at: view.ingest_stops_at,
        };
        let owed = owed(&marks, &labels, now);
        if owed.unpaid_since != marks.unpaid_since {
            sqlx::query!("/*cp:billing_timer_unpaid_since*/ UPDATE public.organization SET unpaid_since=$2 WHERE id=$1",organization,owed.unpaid_since).execute(&mut **tx).await.map_err(TenancyError::db)?;
            run.unpaid_marked = 1;
        }
        if owed.step == AutoDeletionStep::Warn {
            sqlx::query!("/*cp:billing_timer_warned*/ UPDATE public.organization SET autodelete_warned_at=now() WHERE id=$1",organization).execute(&mut **tx).await.map_err(TenancyError::db)?;
            letters::queue_to_owners(tx, &self.keys, Letter::AutoDeletionWarning, organization)
                .await?;
            run.warned = 1;
        }
        Ok(run)
    }
}

/// Commits a successful organization; a failure drops the transaction,
/// which rolls it back, and counts the organization as failed.
async fn committed(tx: Tx<'_>, done: Result<TimerRun, TenancyError>) -> TimerRun {
    let Ok(done) = done else {
        return TimerRun::failed();
    };
    match tx.commit().await {
        Ok(()) => done,
        Err(error) => {
            TenancyError::db(error);
            TimerRun::failed()
        }
    }
}

/// Whether the restore pause holds the billing timers.
pub(super) async fn paused(tx: &mut Tx<'_>) -> Result<bool, TenancyError> {
    let rows=sqlx::query!("/*cp:billing_timer_pause*/ SELECT job FROM public.maintenance_pause WHERE job IN ('billing_timers','all')").fetch_all(&mut **tx).await.map_err(TenancyError::db)?;
    Ok(!rows.is_empty())
}

/// The organization's marks under `FOR UPDATE`, the lock order of every
/// billing write (organization, then its rows).
async fn locked_marks(tx: &mut Tx<'_>, organization: Uuid) -> Result<Option<Marks>, TenancyError> {
    let row=sqlx::query!("/*cp:billing_timer_org_lock*/ SELECT lifecycle_state,created_at,trial_eligible,trial_started_at,unpaid_since,data_kept_at,autodelete_warned_at FROM public.organization WHERE id=$1 FOR UPDATE",organization).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?;
    Ok(row.map(|row| Marks {
        lifecycle_active: row.lifecycle_state == "active",
        created_at: row.created_at,
        trial_eligible: row.trial_eligible,
        trial_started_at: row.trial_started_at,
        unpaid_since: row.unpaid_since,
        data_kept_at: row.data_kept_at,
        autodelete_warned_at: row.autodelete_warned_at,
    }))
}

/// Every organization's marks and labels, read at one clock, and what each
/// owes. An organization with a label the view never gives is skipped and
/// logged: corrupt data is not a reason to stop the others.
async fn read_plan(tx: &mut Tx<'_>, scope: Option<&HashSet<Uuid>>) -> Result<Plan, TenancyError> {
    let now = crate::auth::transaction::now(tx).await?;
    let in_scope = |organization: &Uuid| scope.is_none_or(|scope| scope.contains(organization));
    let stale: BTreeSet<Uuid>=sqlx::query!("/*cp:billing_timer_stale_checkouts*/ SELECT DISTINCT organization_id FROM public.checkout WHERE state='pending' AND expires_at<=now()").fetch_all(&mut **tx).await.map_err(TenancyError::db)?.into_iter().map(|row| row.organization_id).filter(in_scope).collect();
    let labels: HashMap<Uuid, Labels>=sqlx::query!("/*cp:billing_timer_labels*/ SELECT organization_id,billing_state,ingest_stops_at FROM public.organization_billing_state WHERE organization_id IS NOT NULL").fetch_all(&mut **tx).await.map_err(TenancyError::db)?.into_iter().filter_map(|row| {
        let organization = row.organization_id?;
        let billing_state = row.billing_state.as_deref().and_then(BillingLabel::parse);
        Some((organization, Labels { billing_state: billing_state.or_else(unknown_label)?, ingest_stops_at: row.ingest_stops_at }))
    }).collect();
    let rows=sqlx::query!("/*cp:billing_timer_organizations*/ SELECT id,created_at,trial_eligible,trial_started_at,unpaid_since,data_kept_at,autodelete_warned_at FROM public.organization WHERE lifecycle_state='active'").fetch_all(&mut **tx).await.map_err(TenancyError::db)?;
    let mut plan = Plan {
        settle: stale,
        due: Vec::new(),
    };
    for row in rows.into_iter().filter(|row| in_scope(&row.id)) {
        let Some(labels) = labels.get(&row.id) else {
            continue;
        };
        let marks = Marks {
            lifecycle_active: true,
            created_at: row.created_at,
            trial_eligible: row.trial_eligible,
            trial_started_at: row.trial_started_at,
            unpaid_since: row.unpaid_since,
            data_kept_at: row.data_kept_at,
            autodelete_warned_at: row.autodelete_warned_at,
        };
        let owed = owed(&marks, labels, now);
        if owed.unpaid_since != marks.unpaid_since || owed.step == AutoDeletionStep::Warn {
            plan.settle.insert(row.id);
        }
        if owed.step == AutoDeletionStep::Schedule {
            let due = auto_deletion_at(
                owed.unpaid_since,
                marks.data_kept_at,
                marks.autodelete_warned_at,
            )
            .unwrap_or(now);
            plan.due.push((due, row.id));
        }
    }
    plan.due.sort();
    Ok(plan)
}

fn unknown_label() -> Option<BillingLabel> {
    tracing::error!(
        target: "metrilark_storage::billing",
        code = "billing_timer_unknown_label",
        "subscription timer skipped an organization with an unknown billing label"
    );
    None
}

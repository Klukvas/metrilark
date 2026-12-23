//! `metrilark registry reconcile` (ADR-0007 п. 11, ADR-0008 п. 7 and п. 14,
//! 4-07 S11), under `cp_failover`:
//!
//! 1. the deletion runner is paused (`maintenance pause`), so nothing
//!    irreversible runs meanwhile; API, ingestion and worker are the
//!    restore's own steps;
//! 2. every copy event the control plane lacks, and the newest event of each
//!    job, goes through `lifecycle_reconcile_apply` by `lifecycle_seq`;
//! 3. each copy entry the registry lacks is applied (`--confirm`, or the
//!    promote rule) through `deletion_registry_restore` with its own number,
//!    held, or voided by a signed `registry_void/`; the hold is rebuilt from
//!    the copy every time; before any entry is applied the next registry
//!    number is raised to at least `max(copy, journal cursor, verified
//!    voids) + 1` (`deletion_registry_seq_floor`, R-16), so no new fence
//!    takes a held, voided or already journaled number;
//! 4. every job still in `deleting.scheduled` gets `purge_after` of at least
//!    now + 72 h (letters come from step 2);
//! 5. the ClickHouse pass over the whole registry is ADR-0006 §10, run by
//!    `ch restore`; 6. the runner repeats its checks once resumed.
//!
//! A deferred reconcile (a promote that went on without the copy) ends with
//! `export_keys_shred()`. Every run writes one summary `registry.reconcile`
//! event, even when nothing changed: the orphan rule counts its 7 days from it.
//! A repeat applies nothing new.

mod confirm;
mod hold;
mod read;
mod void;

#[cfg(test)]
mod tests;

pub use confirm::{Decision, Mode, PROMOTE_MIN_AGE, applied_max};
pub use read::{CopyEntry, CopyEvent, CopyState, MAX_COPY_SEQ, read_copy};
pub use void::{REGISTRY_VOID_PUBLIC_KEY, VoidKey, VoidRecord, message as void_message, void_key};

use chrono::Duration;
use metrilark_processing::sqlx_error_class;
use metrilark_storage::lifecycle_copy::CopyHistory;
use serde_json::json;
use sqlx::PgPool;
use std::collections::{BTreeMap, BTreeSet};
use thiserror::Error;
use uuid::Uuid;

/// A lost job comes back with the window `lifecycle_schedule` gives it; the
/// function then moves it to at least now + 72 h.
const DELETION_WINDOW: Duration = Duration::days(7);

/// A cancel lost with the tail gets this long to be repeated (step 4).
const RECANCEL_WINDOW: Duration = Duration::hours(72);

/// How this run was asked to go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReconcileOptions {
    pub mode: Mode,
    /// Confirms the whole list the copy shows (ADR-0008 п. 7).
    pub confirm: bool,
    /// A promote's reconcile run later, once the copy came back.
    pub deferred: bool,
    /// `journal_cursor.registry_seq`: numbers end above it too.
    pub journal_registry_seq: i64,
}

/// What one run did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReconcileSummary {
    pub copy_entries: usize,
    pub copy_events: usize,
    pub events_applied: usize,
    pub present: usize,
    pub restored: usize,
    pub held: Vec<(i64, String)>,
    pub voided: usize,
    /// Copy entries whose number the registry holds under another id.
    pub conflicts: Vec<i64>,
    pub skipped: usize,
    pub purge_after_moved: u64,
    pub shredded: Option<i64>,
    pub lower_bound: i64,
}

/// A failed step: a static code, never a statement or its parameters.
#[derive(Debug, Error, PartialEq, Eq)]
#[error("registry reconcile: {0}")]
pub struct ReconcileError(pub &'static str);

impl From<sqlx::Error> for ReconcileError {
    fn from(error: sqlx::Error) -> Self {
        Self(sqlx_error_class(&error))
    }
}

/// Runs steps 1–4 and the summary event; see the module docs.
pub async fn reconcile(
    pool: &PgPool,
    history: &dyn CopyHistory,
    void_key: &VoidKey,
    options: ReconcileOptions,
) -> Result<ReconcileSummary, ReconcileError> {
    require_runner_paused(pool).await?;
    let copy = read::read_copy(history, void_key).await?;
    let lower_bound = lower_bound(copy.max_seq(), options.journal_registry_seq)?;
    let mut summary = ReconcileSummary {
        copy_entries: copy.registry.len(),
        copy_events: copy.lifecycle.len(),
        skipped: copy.skipped,
        lower_bound,
        ..ReconcileSummary::default()
    };
    summary.events_applied = apply_events(pool, &copy).await?;
    apply_registry(pool, &copy, options, &mut summary).await?;
    summary.purge_after_moved = move_purge_after(pool).await?;
    if options.deferred {
        summary.shredded = Some(shred(pool).await?);
    }
    write_summary(pool, options, &summary).await?;
    Ok(summary)
}

/// The first number a new fence may take: above the copy and the journal.
fn lower_bound(copy_max: i64, journal_registry_seq: i64) -> Result<i64, ReconcileError> {
    copy_max
        .max(journal_registry_seq)
        .checked_add(1)
        .ok_or(ReconcileError("registry_seq_out_of_range"))
}

async fn require_runner_paused(pool: &PgPool) -> Result<(), ReconcileError> {
    // membership_owner_check (202612190003) repeats this job set; change both.
    let paused = sqlx::query!(
        "/*cp:reconcile_runner_paused*/ SELECT job FROM public.maintenance_pause WHERE job IN ('all','deletion_runner')"
    )
    .fetch_all(pool)
    .await?;
    if paused.is_empty() {
        return Err(ReconcileError("reconcile_requires_runner_pause"));
    }
    Ok(())
}

/// Step 2, one statement per event so a repeat resumes where this stopped.
async fn apply_events(pool: &PgPool, copy: &CopyState) -> Result<usize, ReconcileError> {
    let present: BTreeSet<i64> = sqlx::query!(
        "/*cp:reconcile_lifecycle_present*/ SELECT lifecycle_seq FROM public.lifecycle_event WHERE lifecycle_seq>=1"
    )
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|row| row.lifecycle_seq)
    .collect();
    let events = confirm::events_to_apply(&copy.lifecycle, &present);
    for event in &events {
        let purge_after = (event.event == "scheduled").then(|| event.at + DELETION_WINDOW);
        sqlx::query!(
            "/*cp:reconcile_lifecycle_apply*/ SELECT public.lifecycle_reconcile_apply($1,$2,$3,$4,$5,$6,$7)",
            event.target_kind,
            event.target_id,
            event.deletion_job_id,
            event.event,
            event.lifecycle_seq,
            event.at,
            purge_after,
        )
        .execute(pool)
        .await?;
    }
    Ok(events.len())
}

/// Step 3: decide, rebuild the hold, then apply what is confirmed.
async fn apply_registry(
    pool: &PgPool,
    copy: &CopyState,
    options: ReconcileOptions,
    summary: &mut ReconcileSummary,
) -> Result<(), ReconcileError> {
    let stored: BTreeMap<i64, Uuid> = sqlx::query!(
        "/*cp:reconcile_registry_present*/ SELECT registry_seq,id FROM public.deletion_registry WHERE registry_seq>=1"
    )
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|row| (row.registry_seq, row.id))
    .collect();
    let mut decisions = Vec::new();
    for entry in &copy.registry {
        let seq = entry.entry.registry_seq;
        match stored.get(&seq) {
            Some(id) if *id != entry.entry.id => summary.conflicts.push(seq),
            stored_id => decisions.push((
                entry,
                confirm::decide(
                    entry,
                    &copy.lifecycle,
                    &copy.voids,
                    options.mode,
                    options.confirm,
                    stored_id.is_some(),
                ),
            )),
        }
    }
    let changes = hold::rebuild(pool, &decisions).await?;
    summary.voided = usize::try_from(changes.voided).unwrap_or(usize::MAX);
    // Before anything is applied: held and voided numbers are never written
    // here, and the journal cursor may be above the whole copy (R-16).
    let floor = confirm::registry_floor(copy, summary.lower_bound);
    if floor >= 1 {
        hold::seq_floor(pool, floor).await?;
    }
    for (entry, decision) in &decisions {
        match decision {
            Decision::Present => summary.present += 1,
            Decision::Hold => summary
                .held
                .push((entry.entry.registry_seq, entry.entry.kind.clone())),
            Decision::Void => {}
            Decision::Apply => {
                restore_entry(pool, entry, summary.lower_bound).await?;
                summary.restored += 1;
            }
        }
    }
    Ok(())
}

async fn restore_entry(
    pool: &PgPool,
    entry: &CopyEntry,
    lower_bound: i64,
) -> Result<(), ReconcileError> {
    sqlx::query!(
        "/*cp:reconcile_registry_restore*/ SELECT public.deletion_registry_restore($1,$2)",
        entry.body,
        lower_bound,
    )
    .execute(pool)
    .await?;
    hold::confirm(pool, entry.entry.registry_seq).await
}

/// Step 4 for jobs the copy does not know yet; the copy's own jobs got
/// theirs, with the letter, in step 2. A promote that cannot read the copy
/// runs it alone (ADR-0007 п. 11). The operator host's clock: a skew of
/// minutes against 72 hours does not matter.
pub(in crate::restore::cp_failover) async fn move_purge_after(
    pool: &PgPool,
) -> Result<u64, ReconcileError> {
    let due = chrono::Utc::now() + RECANCEL_WINDOW;
    let moved = sqlx::query!(
        "/*cp:reconcile_purge_after_recancel*/ UPDATE public.deletion_job SET purge_after=$1 WHERE state='deleting.scheduled' AND purge_after<$1",
        due,
    )
    .execute(pool)
    .await?
    .rows_affected();
    Ok(moved)
}

/// ADR-0008 п. 14 step 5a, owed by a deferred reconcile (finding N3-06).
async fn shred(pool: &PgPool) -> Result<i64, ReconcileError> {
    let row = sqlx::query!(
        "/*cp:reconcile_export_keys_shred*/ SELECT public.export_keys_shred($1) AS shredded",
        false,
    )
    .fetch_one(pool)
    .await?;
    row.shredded
        .ok_or(ReconcileError("export_keys_shred_no_result"))
}

async fn write_summary(
    pool: &PgPool,
    options: ReconcileOptions,
    summary: &ReconcileSummary,
) -> Result<(), ReconcileError> {
    let held: Vec<i64> = summary.held.iter().map(|(seq, _)| *seq).collect();
    let details = json!({
        "mode": options.mode.as_str(),
        "confirm": options.confirm,
        "deferred": options.deferred,
        "copy_entries": summary.copy_entries,
        "copy_events": summary.copy_events,
        "events_applied": summary.events_applied,
        "restored": summary.restored,
        "held": held,
        "voided": summary.voided,
        "conflicts": summary.conflicts,
        "skipped": summary.skipped,
        "purge_after_moved": summary.purge_after_moved,
        "shredded": summary.shredded,
        "lower_bound": summary.lower_bound,
    });
    sqlx::query!(
        "/*cp:reconcile_summary*/ INSERT INTO public.operator_event (actor_kind,target_type,action,details) VALUES ('operator','system','registry.reconcile',$1)",
        details
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// A project still unknown 7 days after the last reconcile gets a project
/// registry entry (ADR-0007 п. 4, 4-06 D-11); returns its `registry_seq`.
pub async fn orphan(
    pool: &PgPool,
    project_id: Uuid,
    organization_id: Uuid,
) -> Result<i64, ReconcileError> {
    let row = sqlx::query!(
        "/*cp:reconcile_registry_orphan_insert*/ SELECT public.registry_orphan_insert($1,$2) AS registry_seq",
        project_id,
        organization_id,
    )
    .fetch_one(pool)
    .await
    .map_err(|error| orphan_error(&error))?;
    row.registry_seq
        .ok_or(ReconcileError("registry_orphan_no_result"))
}

fn orphan_error(error: &sqlx::Error) -> ReconcileError {
    let refusal = error
        .as_database_error()
        .filter(|database| database.code().as_deref() == Some("MLK01"))
        .map(|database| database.message().to_owned());
    match refusal.as_deref() {
        Some("not_an_orphan") => ReconcileError("not_an_orphan"),
        Some("orphan_not_due") => ReconcileError("orphan_not_due"),
        _ => ReconcileError(sqlx_error_class(error)),
    }
}

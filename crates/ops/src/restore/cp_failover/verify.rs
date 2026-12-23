//! The `cp_failover` reads of `restore verify` (ADR-0008 п. 14 step 15,
//! 4-07 S23a): the step-3a row and the salt check from its moment, the
//! export keys left after step 5a, the open registry holds, the projects of
//! deleted organizations, and the verdict's own `restore.run` row.
//! The salt and export-key calls are the literals of [`super::steps`].
use super::FailoverError;
use super::audit::{Run, serialize, step_event};
use super::steps::{SALT_REFUSED, export_keys_shred, salt_restore_check, sql_state};
use crate::restore::verify::{Check, ExportKeysEvidence, Outcome, export_keys};
use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::Acquire;
use sqlx::PgPool;
use std::collections::BTreeSet;
use uuid::Uuid;

/// The newest step-3a row of this restore, by the database clock: a
/// `restore run` row or a `metrilark failover` one (4-08 S18), since a
/// promote is verified like any restore.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SaltStep {
    pub at: DateTime<Utc>,
    /// The row's `result.passed`: a refused step 3a is recorded too.
    pub passed: bool,
}

pub(super) async fn salt_step<'c, A>(
    connection: A,
    since: DateTime<Utc>,
) -> Result<Option<SaltStep>, FailoverError>
where
    A: Acquire<'c, Database = sqlx::Postgres>,
{
    let mut connection = connection.acquire().await?;
    let row = sqlx::query!(
        "/*cp:restore_verify_salt_step*/ SELECT at,details FROM public.operator_event WHERE action IN ('restore.run','failover.run') AND details->>'step'='3a' AND at>=$1 ORDER BY at DESC LIMIT 1",
        since
    )
    .fetch_optional(&mut *connection)
    .await?;
    Ok(row.map(|row| SaltStep {
        at: row.at,
        passed: row.details.pointer("/result/passed") == Some(&Value::Bool(true)),
    }))
}

/// `false` when the function finds a salt older than `opened_at` or salt
/// statistics; any other failure is an error.
pub(super) async fn salt_since(
    pool: &PgPool,
    opened_at: DateTime<Utc>,
) -> Result<bool, FailoverError> {
    match salt_restore_check(pool, Some(opened_at)).await {
        Ok(()) => Ok(true),
        Err(error) if sql_state(&error).as_deref() == Some(SALT_REFUSED) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// `export_keys_shred(dry_run => true)`: the keys a shred would still take.
pub(super) async fn export_keys_left(pool: &PgPool) -> Result<i64, FailoverError> {
    export_keys_shred(pool, true).await
}

/// A slow or crashed verifier cannot supersede a later attempt or step.
#[derive(Debug)]
pub struct Attempt {
    since: DateTime<Utc>,
    id: Uuid,
    history: Option<super::transition::History>,
    export_check: Option<Value>,
    attested: Option<Value>,
}

#[path = "attestation.rs"]
mod attestation;
pub use attestation::Compared;
pub(super) use attestation::matches_binding;

impl Attempt {
    pub(in crate::restore::cp_failover) fn comparison_id(&self) -> Uuid {
        self.id
    }

    /// Includes incomplete chains which cannot yet be checked.
    pub fn replay_pending(&self) -> bool {
        self.history.as_ref().is_some_and(|h| h.replay_pending)
    }

    pub(super) fn retained(&self) -> Option<&super::ledger_gap::Retained> {
        self.history.as_ref()?.retained.as_deref()
    }

    pub fn replay_window(
        &self,
    ) -> Option<&crate::restore::verify::ledger::replay_window::ReplayWindow> {
        self.history.as_ref()?.window.as_ref()
    }

    /// The replay identified by the locked history at verification start.
    pub fn replay_copy(&self) -> Option<&crate::restore::verify::ReplayCopy> {
        self.history.as_ref()?.replay.as_ref()
    }

    pub(super) fn registered_anchor(&self) -> Option<&super::ledger_gap::WorkerAnchor> {
        self.history.as_ref()?.anchor.as_deref()
    }

    /// Check the exact outstanding reservation and replay the audited chain
    /// in one transaction. Never hold this transaction over object reads.
    pub(super) async fn recheck(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        run: Run,
    ) -> Result<(), FailoverError> {
        let pending = self.pending();
        if run != Run::Restore
            || !serialize(tx).await?
            || super::steps::latest(tx, self.since).await?
                != serde_json::json!({"step":"15","result":pending})
            || Box::pin(super::transition::inspect(tx, self.since, Some(&pending))).await?
                != self.history
        {
            return Err(FailoverError("restore_verify_superseded"));
        }
        Ok(())
    }

    fn pending(&self) -> Value {
        let mut row = serde_json::json!({"started_at":self.since,"attempt":self.id,"verified":false,"pending":true});
        if let Some(check) = &self.export_check {
            row["export_keys"] = check.clone();
        }
        row
    }
}

// A separate 5a event would supersede the very verification that
// requested it. Commit the repeat and its evidence with the pending row.
// A failed check rolls back to its savepoint and remains unavailable.
async fn repeat_export_check(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<Outcome, FailoverError> {
    let mut pass = tx.begin().await?;
    let result = async {
        let shredded = export_keys_shred(&mut *pass, false).await?;
        let remaining = export_keys_shred(&mut *pass, true).await?;
        Ok::<_, FailoverError>(ExportKeysEvidence {
            shredded,
            remaining,
        })
    }
    .await;
    match result {
        Ok(evidence) => {
            pass.commit().await?;
            Ok(export_keys(&evidence))
        }
        Err(error) => {
            pass.rollback().await?;
            Ok(Outcome::Unavailable { code: error.0 })
        }
    }
}

pub(super) async fn begin_verify(
    pool: &PgPool,
    run: Run,
    since: DateTime<Utc>,
    repeat_keys: bool,
) -> Result<(Attempt, Option<Outcome>), FailoverError> {
    let mut tx = pool.begin().await?;
    if run != Run::Restore || !serialize(&mut tx).await? {
        return Err(FailoverError("restore_incomplete"));
    }
    // A disconnected writer can lose its lock in the middle of a
    // ClickHouse change. Preflight refusals and unrelated steps must not
    // mask a mutation that still lacks its final, successful audit row.
    for (step, phase) in [
        ("12", Some("before_replay")),
        ("12", Some("after_replay")),
        ("13", None),
        ("14", None),
    ] {
        let row=sqlx::query!("/*cp:restore_mutation_evidence*/ SELECT details FROM public.operator_event WHERE action='restore.run' AND at>=$1 AND details->>'step'=$2 AND details->'result'->>'phase' IS NOT DISTINCT FROM $3 ORDER BY id DESC LIMIT 1",since,step,phase)
            .fetch_optional(&mut *tx).await?;
        if row.is_some_and(|row| {
            row.details["result"]["complete"] != true || row.details["result"]["pending"] == true
        }) {
            return Err(FailoverError("restore_mutation_unconfirmed"));
        }
    }
    let history = Box::pin(super::transition::inspect(&mut tx, since, None)).await?;
    let check = if repeat_keys {
        Some(repeat_export_check(&mut tx).await?)
    } else {
        None
    };
    let attempt = Attempt {
        since,
        id: Uuid::new_v4(),
        history,
        attested: None,
        export_check: check.as_ref().map(|c| c.to_json(Check::ExportKeys)),
    };
    step_event(&mut tx, run, "15", attempt.pending()).await?;
    tx.commit().await?;
    Ok((attempt, check))
}

/// Apply one rule both when writing a result and when replaying it.
/// A negative overall result cannot vouch for unverified ledger data.
pub(super) fn allowed_hourly_report(report: &Value) -> bool {
    report.get("ledger_binding").is_none()
        && report["verified"] == false
        && report["checks"].as_array().is_some_and(|checks| {
            !checks
                .iter()
                .any(|entry| entry["check"] == "ledger" && entry["outcome"] == "passed")
        })
}

pub(super) async fn record_verify(
    pool: &PgPool,
    run: Run,
    attempt: Attempt,
    report: &mut Value,
) -> Result<(), FailoverError> {
    let mut tx = pool.begin().await?;
    if report["started_at"] != serde_json::json!(attempt.since)
        || report.get("pending").is_some()
        || attempt
            .export_check
            .as_ref()
            .is_some_and(|check| report.pointer("/checks/2") != Some(check))
    {
        return Err(FailoverError("restore_verify_superseded"));
    }
    Box::pin(attempt.recheck(&mut tx, run)).await?;
    if attempt
        .replay_copy()
        .is_some_and(|copy| !copy.supports(report))
    {
        return Err(FailoverError("restore_verify_superseded"));
    }
    if report.get("ledger_binding").is_some() {
        return Err(FailoverError("restore_verify_superseded"));
    }
    // Keep diagnostic attempts available, but a pending interval
    // cannot certify a ledger outcome or a successful restore.
    if attempt.replay_pending() && !allowed_hourly_report(report) {
        return Err(FailoverError("ledger_hourly_evidence_unavailable"));
    }
    // A caller cannot supply a receipt or promote a diagnostic result.
    if attempt.history.as_ref().is_some_and(|h| h.hourly) && !allowed_hourly_report(report) {
        Box::pin(attempt.attach_ledger_binding(&mut tx, report)).await?;
    }
    report["attempt"] = serde_json::json!(attempt.id);
    step_event(&mut tx, run, "15", report.clone()).await?;
    tx.commit().await?;
    Ok(())
}

/// The `registry_seq` of every hold neither confirmed nor voided: entries
/// reconcile left out of `deletion_registry` on purpose.
pub(super) async fn open_holds(pool: &PgPool) -> Result<BTreeSet<i64>, FailoverError> {
    let rows = sqlx::query!(
        "/*cp:restore_verify_open_holds*/ SELECT registry_seq FROM public.registry_hold WHERE confirmed_at IS NULL AND voided_at IS NULL"
    )
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|row| row.registry_seq).collect())
}

/// `(project, organization)` of the control plane's projects of these
/// organizations.
pub(super) async fn organization_projects(
    pool: &PgPool,
    organizations: &[Uuid],
) -> Result<Vec<(Uuid, Uuid)>, FailoverError> {
    let rows = sqlx::query!(
        "/*cp:restore_verify_org_projects*/ SELECT id,organization_id FROM public.project WHERE organization_id=ANY($1)",
        organizations
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| (row.id, row.organization_id))
        .collect())
}

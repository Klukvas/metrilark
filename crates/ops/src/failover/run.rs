//! The order of `metrilark failover` (see the module table in [`super`]).

use super::{
    ControlPlane, FailoverDone, FailoverOutcome, FailoverPlan, FailoverProgress, FailoverRunError,
    FailureEvidence, Hosts, Journal, PortError, Promoted, RegistryStep,
};
use crate::restore::core::matrix::Admission;
use crate::restore::core::promote_actor::FenceReceipt;
use crate::restore::cp_failover::reconcile::ReconcileError;
use crate::restore::cp_failover::{BillingRelease, FailoverError, Reapplied};
use chrono::Duration;
use metrilark_storage::lifecycle_copy::CopyHistory;
use serde_json::json;

/// Step 10 asks the provider about everything since this long before the
/// failover began (ADR-0008 п. 13).
const RECONCILE_LOOKBACK_HOURS: i64 = 24;
/// The copy's store did not answer: promote goes on without it (ADR-0007
/// п. 11). A refused or forged answer is not this: the run stops.
const COPY_UNAVAILABLE: [&str; 3] = [
    "lifecycle_copy_unreachable",
    "lifecycle_copy_service",
    "lifecycle_copy_outcome_unknown",
];
const RUNNER_PAUSE_REASON: &str = "failover: registry copy unavailable, reconcile deferred";

/// Runs one failover; see the module docs for the order. Nothing opens
/// unless every step before it held.
pub async fn run(
    plan: &FailoverPlan,
    hosts: &mut impl Hosts,
    journal: &mut impl Journal,
    control_plane: &impl ControlPlane,
    copy: &dyn CopyHistory,
) -> Result<FailoverDone, FailoverRunError> {
    hosts.ready().map_err(port("pre"))?;
    journal.ready().map_err(port("pre"))?;
    let progress = control_plane.progress().await.map_err(control("pre"))?;
    check_progress(plan, progress)?;
    if progress.opening {
        return resume(plan, hosts, control_plane, progress).await;
    }
    let evidence = hosts.failure().await.map_err(port("pre"))?;
    check_failure(plan, evidence)?;
    hosts.close().await.map_err(port("1"))?;
    let (fence, promoted) = fence_and_promote(plan, hosts).await?;
    // 3a is the first write on the promoted control plane (finding N3-06);
    // the fence and the promotion are recorded whatever it found.
    let salt = control_plane.salt_check().await;
    let recorded = record_promotion(control_plane, plan, evidence, &fence, &promoted).await;
    salt.map_err(control("3a"))?;
    recorded?;
    close_jobs(plan, journal, control_plane).await?;
    let registry = reconcile(journal, control_plane, copy).await?;
    let reapplied = reapply(plan, control_plane).await?;
    let shredded = control_plane.shred_keys().await.map_err(control("5a"))?;
    let quarantined = control_plane
        .quarantine(plan.started_at)
        .await
        .map_err(control("6"))?;
    hand_off(plan, journal, control_plane, &promoted).await?;
    let billing = billing(plan, hosts, control_plane).await?;
    open(plan, hosts, control_plane).await?;
    finish(control_plane).await?;
    Ok(FailoverDone::Completed(Box::new(FailoverOutcome {
        registry,
        reapplied,
        shredded,
        quarantined,
        billing,
    })))
}

/// A repeat never resumes an operation that finished: its rows may be a
/// drill's or an old runbook's, and its `started_at` is the one its letters
/// and billing went by. Step 11 follows step 3, so an operation that began
/// opening without a readable `started_at` on record is not resumed either.
fn check_progress(plan: &FailoverPlan, progress: FailoverProgress) -> Result<(), FailoverRunError> {
    if progress.finished {
        return Err(refused("pre", "failover_already_finished"));
    }
    match progress.started_at {
        Some(pinned) if pinned != plan.started_at => Err(refused("pre", "started_at_mismatch")),
        None if progress.opening => Err(refused("pre", "started_at_unpinned")),
        _ => Ok(()),
    }
}

/// ADR-0001 §4 steps 3–4: this operation's fence, then its promotion. Both
/// read back what an earlier run of the operation did.
async fn fence_and_promote(
    plan: &FailoverPlan,
    hosts: &mut impl Hosts,
) -> Result<(FenceReceipt, Promoted), FailoverRunError> {
    let fence = hosts.fence(plan.operation).await.map_err(port("3"))?;
    if fence.operation != plan.operation {
        return Err(refused("3", "no_fence"));
    }
    let promoted = hosts
        .promote(plan.operation, &fence)
        .await
        .map_err(port("3"))?;
    check_promoted(plan, &promoted)?;
    Ok((fence, promoted))
}

/// A repeat after step 11 began: the rows say how far it got, the hosts and
/// the base say whether that still holds. Nothing closes again: ingestion
/// may be serving. A row alone never opens anything: the fence and the
/// promotion are read back first (ADR-0001 §4 step 3).
async fn resume(
    plan: &FailoverPlan,
    hosts: &mut impl Hosts,
    control_plane: &impl ControlPlane,
    progress: FailoverProgress,
) -> Result<FailoverDone, FailoverRunError> {
    fence_and_promote(plan, hosts).await?;
    let checked_at = progress
        .salt_checked_at
        .ok_or(refused("3a", "salt_step_missing"))?;
    let clean = control_plane
        .salt_check_since(checked_at)
        .await
        .map_err(control("3a"))?;
    if !clean {
        return Err(refused("3a", "salt_check_failed"));
    }
    let shredded = control_plane.shred_keys().await.map_err(control("5a"))?;
    open_hosts(hosts).await?;
    open_cabinet(plan, hosts, control_plane).await?;
    finish(control_plane).await?;
    Ok(FailoverDone::Resumed { shredded })
}

/// The last row, after the API opened: from here a repeat is refused.
async fn finish(control_plane: &impl ControlPlane) -> Result<(), FailoverRunError> {
    control_plane
        .record("done", json!({"api_open": true}))
        .await
        .map_err(control("done"))
}

/// ADR-0001 §4 steps 1–2. Recorded with step 3: the control plane is a
/// replica until then.
fn check_failure(plan: &FailoverPlan, evidence: FailureEvidence) -> Result<(), FailoverRunError> {
    if !evidence.confirmed_externally {
        return Err(refused("pre", "failure_not_confirmed"));
    }
    if evidence.degradation_window_open && !plan.accept_degradation_loss {
        return Err(refused("pre", "degradation_window_open"));
    }
    Ok(())
}

/// The receipt must be this operation's, and the control plane out of
/// recovery: a replica would take no step anyway, but it would fail later
/// and less clearly.
fn check_promoted(plan: &FailoverPlan, promoted: &Promoted) -> Result<(), FailoverRunError> {
    if promoted.journal.operation != plan.operation {
        return Err(refused("3", "promotion_receipt_foreign"));
    }
    if promoted.control_plane_in_recovery {
        return Err(refused("3", "control_plane_not_promoted"));
    }
    Ok(())
}

async fn record_promotion(
    control_plane: &impl ControlPlane,
    plan: &FailoverPlan,
    evidence: FailureEvidence,
    fence: &FenceReceipt,
    promoted: &Promoted,
) -> Result<(), FailoverRunError> {
    let receipt = &promoted.journal;
    let details = json!({
        "started_at": plan.started_at,
        "confirmed_externally": evidence.confirmed_externally,
        "degradation_window_open": evidence.degradation_window_open,
        "degradation_loss_accepted": plan.accept_degradation_loss,
        "fenced_slot": fence.fenced_slot.as_str(),
        "fenced_activation": fence.fenced_activation,
        "promoted_slot": receipt.slot.as_str(),
        "parent_generation": receipt.parent_generation,
        "child_timeline": receipt.child_timeline,
        "fork_lsn": receipt.fork_lsn,
    });
    control_plane
        .record("3", details)
        .await
        .map_err(control("3"))
}

/// Step 1 on the promoted bases, before any job of theirs runs. Its one row
/// is the control plane's pause row, as in `restore run`.
async fn close_jobs(
    plan: &FailoverPlan,
    journal: &mut impl Journal,
    control_plane: &impl ControlPlane,
) -> Result<(), FailoverRunError> {
    control_plane
        .pause_for_restore(&plan.reason)
        .await
        .map_err(control("1"))?;
    journal
        .pause_maintenance(&plan.reason)
        .await
        .map(|_| ())
        .map_err(port("1"))
}

/// Step 4. Only an unreachable copy defers it (ADR-0007 п. 11): the runner
/// stays paused and every scheduled purge waits 72 h until `registry
/// reconcile --deferred`, which shreds the keys again.
async fn reconcile(
    journal: &mut impl Journal,
    control_plane: &impl ControlPlane,
    copy: &dyn CopyHistory,
) -> Result<RegistryStep, FailoverRunError> {
    let registry_seq = journal.registry_seq().await.map_err(port("4"))?;
    match control_plane.reconcile(copy, registry_seq).await {
        Ok(summary) => {
            let details = json!({
                "deferred": false,
                "restored": summary.restored,
                "held": summary.held.len(),
                "conflicts": summary.conflicts.len(),
            });
            control_plane
                .record("4", details)
                .await
                .map_err(control("4"))?;
            Ok(RegistryStep::Reconciled(summary))
        }
        Err(ReconcileError(code)) if COPY_UNAVAILABLE.contains(&code) => {
            // ADR-0007 п. 11: the operator must hear that deletions wait.
            tracing::warn!(
                code = "failover_reconcile_deferred",
                reason = code,
                "failover deferred the registry reconcile; the copy did not answer"
            );
            control_plane
                .pause_runner(RUNNER_PAUSE_REASON)
                .await
                .map_err(control("4"))?;
            let moved = control_plane.defer_purge().await.map_err(control("4"))?;
            let details = json!({"deferred": true, "copy": code, "purge_after_moved": moved});
            control_plane
                .record("4", details)
                .await
                .map_err(control("4"))?;
            Ok(RegistryStep::Deferred(code))
        }
        Err(ReconcileError(code)) => Err(failed("4", code)),
    }
}

/// Step 5. The control plane emits owner alerts after the deletion commits.
/// A database refusal still stops the operation before anything can reopen.
async fn reapply(
    plan: &FailoverPlan,
    control_plane: &impl ControlPlane,
) -> Result<Reapplied, FailoverRunError> {
    control_plane
        .reapply_accounts(plan.started_at)
        .await
        .map_err(control("5"))
}

/// Steps 7–9 up to the final seed. A closed admission is INCOMPLETE:
/// nothing opens, the operator takes it from here (ADR-0008 п. 14 step 8).
async fn hand_off(
    plan: &FailoverPlan,
    journal: &mut impl Journal,
    control_plane: &impl ControlPlane,
    promoted: &Promoted,
) -> Result<(), FailoverRunError> {
    let admission = journal
        .hand_off(plan.operation, &promoted.journal)
        .await
        .map_err(port("8"))?;
    let open = admission == Admission::AfterSeed;
    let details = json!({"admission": if open { "after_seed" } else { "closed" }});
    control_plane
        .record("8", details)
        .await
        .map_err(control("8"))?;
    if open {
        Ok(())
    } else {
        Err(refused("8", "admission_closed"))
    }
}

/// Step 10. A provider that did not answer leaves billing read-only and the
/// calls held; the run goes on (ADR-0008 п. 14 step 10).
async fn billing(
    plan: &FailoverPlan,
    hosts: &mut impl Hosts,
    control_plane: &impl ControlPlane,
) -> Result<BillingRelease, FailoverRunError> {
    let since = plan.started_at - Duration::hours(RECONCILE_LOOKBACK_HOURS);
    let exit_code = hosts.billing_reconcile(since).await.map_err(port("10"))?;
    control_plane
        .release_billing(exit_code)
        .await
        .map_err(control("10"))
}

/// Steps 11 and 11a: ingestion, the salt rotator, then the cabinet. The
/// step-11 row comes first: it is the fact a repeat resumes from, so no
/// repeat closes what may already be open.
async fn open(
    plan: &FailoverPlan,
    hosts: &mut impl Hosts,
    control_plane: &impl ControlPlane,
) -> Result<(), FailoverRunError> {
    let details = json!({"opens": ["ingest", "salt_rotator"]});
    control_plane
        .record("11", details)
        .await
        .map_err(control("11"))?;
    open_hosts(hosts).await?;
    open_cabinet(plan, hosts, control_plane).await
}

/// Step 11 on the hosts; both calls leave an open service open.
async fn open_hosts(hosts: &mut impl Hosts) -> Result<(), FailoverRunError> {
    hosts.open_ingest().await.map_err(port("11"))?;
    hosts.start_salt_rotator().await.map_err(port("11"))
}

/// Step 11a.
async fn open_cabinet(
    plan: &FailoverPlan,
    hosts: &mut impl Hosts,
    control_plane: &impl ControlPlane,
) -> Result<(), FailoverRunError> {
    control_plane
        .open_cabinet(plan.started_at)
        .await
        .map_err(control("11a"))?;
    hosts.open_api().await.map_err(port("11a"))
}

const fn refused(step: &'static str, code: &'static str) -> FailoverRunError {
    FailoverRunError::Refused { step, code }
}

const fn failed(step: &'static str, code: &'static str) -> FailoverRunError {
    FailoverRunError::Failed { step, code }
}

fn port(step: &'static str) -> impl Fn(PortError) -> FailoverRunError {
    move |PortError(code)| failed(step, code)
}

/// A control-plane step. The salt check's own refusal is a refusal: the
/// base carries salt, which no retry fixes.
fn control(step: &'static str) -> impl Fn(FailoverError) -> FailoverRunError {
    move |FailoverError(code)| match code {
        "salt_check_failed" => refused(step, code),
        _ => failed(step, code),
    }
}

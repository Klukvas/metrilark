//! Steps 6 and 10 of ADR-0008 п. 14 (K-15, 4-07 S22).
//!
//! Step 6 cancels every letter queued before the restore began, through the
//! first-terminal trigger (server `terminal_at`, recipient NULL), and puts
//! the provider calls in quarantine (`held`): the restored subscription
//! state may be stale. Letters queued by the restore itself (reconcile,
//! restore notices) are newer and go out.
//!
//! Step 10 ends with a reconciled provider: the billing rows go and each
//! held call is decided again from the reconciled state of its deletion job,
//! not run blindly. A cancel of a job that was cancelled meanwhile, or a
//! resume of a job that is no longer cancelled, fails instead of running.

use super::FailoverError;
use super::audit::{Run, record, step_event};
use super::maintenance;
use super::steps::BILLING_PAUSES;
use chrono::{DateTime, Utc};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

/// `api billing-reconcile`: the provider answered and every subscription
/// is current (4-04 S12).
pub const RECONCILED: i32 = 0;
/// `api billing-reconcile`: the provider did not answer; retry later.
pub const PROVIDER_UNAVAILABLE: i32 = 75;

/// What step 6 did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Quarantined {
    pub letters_cancelled: u64,
    pub provider_calls_held: u64,
}

/// What the end of step 10 did with a reconcile's exit code.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BillingRelease {
    pub reconciled: bool,
    pub pauses_released: u64,
    pub calls_released: u64,
    pub calls_dropped: u64,
}

/// Step 6, in one transaction with its event.
pub(super) async fn quarantine(
    pool: &PgPool,
    run: Run,
    restore_started_at: DateTime<Utc>,
) -> Result<Quarantined, FailoverError> {
    let mut tx = pool.begin().await?;
    super::audit::serialize(&mut tx).await?;
    let letters_cancelled = sqlx::query!(
        "/*cp:restore_mail_cancel*/ UPDATE public.notification_outbox SET state='cancelled' WHERE state IN ('pending','deferred','sending') AND created_at<$1",
        restore_started_at
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    let provider_calls_held = sqlx::query!(
        "/*cp:restore_provider_hold*/ UPDATE public.provider_outbox SET state='held' WHERE state='pending'"
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    let details = json!({
        "letters_cancelled": letters_cancelled,
        "provider_calls_held": provider_calls_held,
    });
    step_event(&mut tx, run, "6", details).await?;
    tx.commit().await?;
    Ok(Quarantined {
        letters_cancelled,
        provider_calls_held,
    })
}

/// End of step 10 and `restore billing-reconcile`: the reconcile's exit code
/// is recorded; only a reconciled provider releases billing and the calls.
pub(super) async fn release_billing(
    pool: &PgPool,
    run: Run,
    exit_code: i32,
) -> Result<BillingRelease, FailoverError> {
    let mut outcome = BillingRelease {
        reconciled: exit_code == RECONCILED,
        ..BillingRelease::default()
    };
    if outcome.reconciled {
        let (released, dropped) = decide_held_calls(pool).await?;
        outcome.calls_released = released;
        outcome.calls_dropped = dropped;
        for job in BILLING_PAUSES {
            if maintenance::resume_job(pool, job).await? {
                outcome.pauses_released += 1;
            }
        }
    }
    let details = json!({
        "exit_code": exit_code,
        "reconciled": outcome.reconciled,
        "pauses_released": outcome.pauses_released,
        "calls_released": outcome.calls_released,
        "calls_dropped": outcome.calls_dropped,
    });
    record(pool, run, "10", details).await?;
    Ok(outcome)
}

/// Each held call against the reconciled state of its deletion job.
async fn decide_held_calls(pool: &PgPool) -> Result<(u64, u64), FailoverError> {
    let held = sqlx::query!(
        "/*cp:restore_provider_held*/ SELECT id,deletion_job_id,kind FROM public.provider_outbox WHERE state='held' ORDER BY created_at"
    )
    .fetch_all(pool)
    .await?;
    let (mut released, mut dropped) = (0, 0);
    for call in held {
        let job_state = job_state(pool, call.deletion_job_id).await?;
        let next = if still_due(&call.kind, job_state.as_deref()) {
            released += 1;
            "pending"
        } else {
            dropped += 1;
            "failed"
        };
        sqlx::query!(
            "/*cp:restore_provider_decide*/ UPDATE public.provider_outbox SET state=$1 WHERE id=$2 AND state='held'",
            next,
            call.id
        )
        .execute(pool)
        .await?;
    }
    Ok((released, dropped))
}

async fn job_state(pool: &PgPool, job: Option<Uuid>) -> Result<Option<String>, FailoverError> {
    let Some(job) = job else {
        return Ok(None);
    };
    let row = sqlx::query!(
        "/*cp:restore_provider_job*/ SELECT state FROM public.deletion_job WHERE id=$1",
        job
    )
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|row| row.state))
}

/// A cancel belongs to a deletion still under way; a resume to one that was
/// cancelled. A call without its job is not run on a guess.
fn still_due(kind: &str, job_state: Option<&str>) -> bool {
    match (kind, job_state) {
        ("resume", Some(state)) => state == "cancelled",
        ("cancel_now" | "cancel_at_period_end", Some(state)) => state != "cancelled",
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::still_due;

    #[test]
    fn held_calls_follow_the_reconciled_job() {
        assert!(still_due("cancel_now", Some("deleting.scheduled")));
        assert!(still_due("cancel_at_period_end", Some("deleting.fenced")));
        assert!(!still_due("cancel_now", Some("cancelled")));
        assert!(still_due("resume", Some("cancelled")));
        assert!(!still_due("resume", Some("deleting.scheduled")));
        assert!(!still_due("cancel_now", None));
        assert!(!still_due("unknown", Some("cancelled")));
    }
}

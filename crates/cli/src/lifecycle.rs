//! `metrilark lifecycle cancel` and `metrilark deletion run --now
//! --skip-grace` (4-06 S15): the operator's cancel and the break-glass fence,
//! only through the S6 functions under `cp_operator_cli`.
use crate::{explicit_uuid, output, settings, with_operator};
use metrilark_storage::lifecycle_copy::S3Copy;
use metrilark_storage::operator::{BreakGlassTarget, CancelOutcome, LifecycleOperatorError};

/// `lifecycle cancel --job <uuid> --reason <text>`. The copy client is built
/// before the database is touched: no copy, no cancel.
pub fn cancel(job: &str, reason: &str) -> Result<(), &'static str> {
    let job = explicit_uuid(job)?;
    if reason.trim().is_empty() {
        return Err("invalid_arguments");
    }
    let (copy_settings, env) = settings::load_lifecycle_copy()?;
    let outcome = with_operator(|operator| async move {
        let copy = S3Copy::from_config(&copy_settings, env)?;
        operator
            .cancel_deletion(job, reason, &copy)
            .await
            .map_err(|error| code(error, "lifecycle_cancel_failed"))
    })?;
    match outcome {
        CancelOutcome::Cancelled { lifecycle_seq } => output(&format!(
            "deletion cancelled: lifecycle_seq={lifecycle_seq}\n"
        )),
        CancelOutcome::AlreadyCancelled { lifecycle_seq } => output(&format!(
            "deletion already cancelled: lifecycle_seq={lifecycle_seq}\n"
        )),
    }
}

/// `deletion run --now --skip-grace --project|--organization <uuid>
/// --request-ref <ref>`: only on the owner's written request (ADR-0007 п. 3).
pub fn run_now(kind: &str, id: &str, request_ref: &str) -> Result<(), &'static str> {
    let id = explicit_uuid(id)?;
    let target = match kind {
        "--project" => BreakGlassTarget::Project(id),
        "--organization" => BreakGlassTarget::Organization(id),
        _ => return Err("invalid_arguments"),
    };
    if request_ref.trim().is_empty() {
        return Err("invalid_arguments");
    }
    let registry_seq = with_operator(|operator| async move {
        operator
            .break_glass_fence(target, request_ref)
            .await
            .map_err(|error| code(error, "deletion_run_failed"))
    })?;
    output(&format!("deletion fenced: registry_seq={registry_seq}\n"))
}

fn code(error: LifecycleOperatorError, failed: &'static str) -> &'static str {
    match error {
        LifecycleOperatorError::InvalidInput => "invalid_arguments",
        LifecycleOperatorError::NotFound => "lifecycle_target_not_found",
        LifecycleOperatorError::InvalidState => "invalid_lifecycle_state",
        LifecycleOperatorError::NotCancellable => "deletion_not_cancellable",
        LifecycleOperatorError::FenceNotDue => "fence_not_due",
        LifecycleOperatorError::FenceHeld => "fence_held",
        LifecycleOperatorError::CopyUnavailable => "lifecycle_copy_unavailable",
        LifecycleOperatorError::Storage(_) => failed,
    }
}

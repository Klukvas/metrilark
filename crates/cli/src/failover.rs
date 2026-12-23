//! Commands under `cp_failover` (4-07 S10): `maintenance pause|resume` and
//! `auth revoke-all|expire-tokens`, steps 1, 5 and 16 of ADR-0008 п. 14.
//! Only `METRILARK__FAILOVER_DB__*` is read; the operator login of
//! `auth revoke` is never used here.
use crate::{output, settings};
use metrilark_core::telemetry::{self, LogFormat};
use metrilark_ops::restore::cp_failover::{Failover, FailoverError, MaintenanceJob};

/// `maintenance pause <job> --reason <text>`.
pub fn pause(job: &str, reason: &str) -> Result<(), &'static str> {
    let job = MaintenanceJob::parse(job).ok_or("invalid_arguments")?;
    if reason.trim().is_empty() {
        return Err("invalid_arguments");
    }
    let changed = with_failover(|failover| async move {
        failover
            .pause(job, reason)
            .await
            .map_err(|error| failed(&error, "maintenance_pause_failed"))
    })?;
    let state = if changed { "paused" } else { "already paused" };
    output(&format!("maintenance {state}: job={}\n", job.as_str()))
}

/// `maintenance resume <job>`.
pub fn resume(job: &str) -> Result<(), &'static str> {
    let job = MaintenanceJob::parse(job).ok_or("invalid_arguments")?;
    let changed = with_failover(|failover| async move {
        failover
            .resume(job)
            .await
            .map_err(|error| failed(&error, "maintenance_resume_failed"))
    })?;
    let state = if changed { "resumed" } else { "not paused" };
    output(&format!("maintenance {state}: job={}\n", job.as_str()))
}

/// `auth revoke-all`.
pub fn revoke_all() -> Result<(), &'static str> {
    let sessions = with_failover(|failover| async move {
        failover
            .revoke_all()
            .await
            .map_err(|error| failed(&error, "auth_revoke_all_failed"))
    })?;
    output(&format!("all sessions revoked: sessions={sessions}\n"))
}

/// `auth expire-tokens`.
pub fn expire_tokens() -> Result<(), &'static str> {
    let expired = with_failover(|failover| async move {
        failover
            .expire_tokens()
            .await
            .map_err(|error| failed(&error, "auth_expire_tokens_failed"))
    })?;
    output(&format!(
        "tokens expired: tokens={} email_change_tokens={} invitation_addresses={}\n",
        expired.tokens, expired.email_change_tokens, expired.invitation_addresses,
    ))
}

/// A refused grant is its own code: the wrong login, not a broken database.
pub(crate) fn failed(error: &FailoverError, code: &'static str) -> &'static str {
    match error.0 {
        "db_permission_denied" => "failover_permission_denied",
        _ => code,
    }
}

/// Runs one step under `cp_failover` on a fresh runtime and closes the pool.
pub(crate) fn with_failover<T, F, Fut>(call: F) -> Result<T, &'static str>
where
    F: FnOnce(Failover) -> Fut,
    Fut: std::future::Future<Output = Result<T, &'static str>>,
{
    telemetry::init(LogFormat::Json).map_err(|_| "telemetry_initialization_failed")?;
    let settings = settings::load_failover()?;
    block_on(async {
        let pool = metrilark_storage::postgres::lazy_pool(&settings, "failover_db")
            .map_err(|_| "failover_credentials_invalid")?;
        let failover = Failover::new(pool);
        let result = call(failover.clone()).await;
        failover.close().await;
        result
    })
}

/// One future on a fresh current-thread runtime.
pub(crate) fn block_on<T>(
    work: impl std::future::Future<Output = Result<T, &'static str>>,
) -> Result<T, &'static str> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "runtime_initialization_failed")?
        .block_on(work)
}

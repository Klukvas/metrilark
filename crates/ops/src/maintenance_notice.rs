//! `metrilark email maintenance-notice --start <rfc3339>` (4-08 S15): the
//! announcement of planned maintenance with ingestion stopped, which the
//! availability method requires by letter to owners and admins of every
//! organization no later than 72 h ahead (operations, «Исключения»).
//!
//! An outbox row has no column for the window, so the letter derives it from
//! its own `created_at`: the first 01:00 UTC at least 72 h later
//! ([`maintenance_window_start`]). The operator names that instant in
//! `--start`; the command refuses any other, so the letters never promise a
//! window the operator did not mean. One letter per user who is an owner or
//! admin of an active organization, addressed by `user_id` like the owner
//! assignment letter, under `cp_operator_cli`'s existing INSERT.
//!
//! Every run that queues letters also writes `email.maintenance_notice` to
//! `operator_event` with details `{start}`, in the same transaction (4-08
//! S15b): a repeat sends the letters again, and the journal is where the
//! operator sees that an announcement already went out.

use chrono::{DateTime, SecondsFormat, Utc};
use metrilark_processing::sqlx_error_class;
use metrilark_storage::mail::maintenance_window_start;
use serde_json::json;
use sqlx::PgPool;
use std::collections::BTreeSet;
use thiserror::Error;
use uuid::Uuid;

/// `recipient_limit_hmac` is NOT NULL, but this identity neither reads
/// addresses nor holds the limit key; no budget counts this kind. The same
/// stand-in as the owner assignment letter (`storage::operator`).
const NO_ADDRESS_MAC: [u8; 32] = [0; 32];

#[derive(Debug, Error, PartialEq, Eq)]
pub enum MaintenanceNoticeError {
    /// `--start` is not the window a letter written now announces.
    #[error("maintenance_start_mismatch")]
    StartMismatch { expected: DateTime<Utc> },
    #[error("maintenance notice storage: {0}")]
    Db(&'static str),
}

impl From<sqlx::Error> for MaintenanceNoticeError {
    fn from(error: sqlx::Error) -> Self {
        Self::Db(sqlx_error_class(&error))
    }
}

/// Queues the letters announcing the window at `start` and journals the
/// run. Returns how many letters.
pub async fn queue_maintenance_notice(
    pool: &PgPool,
    start: DateTime<Utc>,
) -> Result<u64, MaintenanceNoticeError> {
    let mut tx = pool.begin().await?;
    // `created_at` defaults to the transaction's now(): the same instant.
    let now = sqlx::query!("/*cp:operator_maintenance_notice_now*/ SELECT now() AS server_now")
        .fetch_one(&mut *tx)
        .await?
        .server_now
        .ok_or(MaintenanceNoticeError::Db("db_unavailable"))?;
    let expected = maintenance_window_start(now);
    if expected != start {
        return Err(MaintenanceNoticeError::StartMismatch { expected });
    }
    let organizations: BTreeSet<Uuid> = sqlx::query!(
        "/*cp:operator_maintenance_notice_organizations*/ SELECT id FROM public.organization WHERE lifecycle_state='active'"
    )
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .map(|row| row.id)
    .collect();
    let managers = sqlx::query!(
        "/*cp:operator_maintenance_notice_managers*/ SELECT organization_id,user_id FROM public.membership WHERE role IN ('owner','admin')"
    )
    .fetch_all(&mut *tx)
    .await?;
    let candidates: BTreeSet<Uuid> = managers
        .into_iter()
        .filter(|row| organizations.contains(&row.organization_id))
        .map(|row| row.user_id)
        .collect();
    let candidates: Vec<Uuid> = candidates.into_iter().collect();
    let users = sqlx::query!(
        "/*cp:operator_maintenance_notice_users*/ SELECT id FROM public.user WHERE id=ANY($1) AND state='active'",
        &candidates
    )
    .fetch_all(&mut *tx)
    .await?;
    let recipients: BTreeSet<Uuid> = users.into_iter().map(|row| row.id).collect();
    for user in &recipients {
        sqlx::query!("/*cp:operator_maintenance_letter*/ INSERT INTO public.notification_outbox (kind,user_id,recipient_limit_hmac) VALUES ('maintenance.planned',$1,$2)",user,NO_ADDRESS_MAC.as_slice()).execute(&mut *tx).await?;
    }
    let details = json!({ "start": start.to_rfc3339_opts(SecondsFormat::Secs, true) });
    sqlx::query!(
        "/*cp:operator_maintenance_notice_journal*/ INSERT INTO public.operator_event (actor_kind,target_type,action,details) VALUES ('operator','notification_outbox','email.maintenance_notice',$1)",
        details
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(recipients.len() as u64)
}

//! The control-plane side of `ch restore` steps 13–14 under `cp_restore`
//! (ADR-0008 п. 14; grants of 4-07 S3 and S21b): both floors of a project,
//! the environment ids, and `data_gaps`. ClickHouse computes the values
//! (`restore::clickhouse`).
pub use crate::restore::clickhouse::floors::ProjectFloors;
pub use crate::restore::clickhouse::gaps::{Break, GapReason, GapRow};
use crate::restore::cp_restore::RestoreReadError;
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use std::collections::HashSet;
use uuid::Uuid;

/// Step 13: a floor ClickHouse has no rows for keeps its stored value.
pub async fn write_floors(
    pool: &PgPool,
    floors: &[ProjectFloors],
) -> Result<u64, RestoreReadError> {
    let mut updated = 0;
    for floor in floors {
        if let Some(day) = floor.raw_floor_date {
            updated += sqlx::query!(
                "/*cp:restore_project_raw_floor*/ UPDATE public.project SET raw_floor_date=$2 WHERE id=$1",
                floor.project_id,
                day
            )
            .execute(pool)
            .await?
            .rows_affected();
        }
        if let Some(day) = floor.agg_floor_date {
            updated += sqlx::query!(
                "/*cp:restore_project_agg_floor*/ UPDATE public.project SET agg_floor_date=$2 WHERE id=$1",
                floor.project_id,
                day
            )
            .execute(pool)
            .await?
            .rows_affected();
        }
    }
    Ok(updated)
}

/// Environment ids read per round trip.
const ENVIRONMENT_PAGE: usize = 1_000;

/// Step 14: every environment of the restored control plane as
/// `(project_id, environment_id)`, including one created in the window the
/// restore lost, which has no ClickHouse rows. Keyset pages by id.
pub async fn environments(pool: &PgPool) -> Result<Vec<(Uuid, Uuid)>, RestoreReadError> {
    let limit = i64::try_from(ENVIRONMENT_PAGE).unwrap_or(i64::MAX);
    let mut after = Uuid::nil();
    let mut found = Vec::new();
    loop {
        let page = sqlx::query!(
            "/*cp:restore_environments*/ SELECT id,project_id FROM public.environment WHERE id > $1 ORDER BY id LIMIT $2",
            after,
            limit
        )
        .fetch_all(pool)
        .await?;
        let is_last = page.len() < ENVIRONMENT_PAGE;
        if let Some(row) = page.last() {
            after = row.id;
        }
        found.extend(page.into_iter().map(|row| (row.project_id, row.id)));
        if is_last {
            return Ok(found);
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GapsWritten {
    pub inserted: u64,
    /// Already recorded by an earlier run of the same restore.
    pub existing: u64,
    /// Environments the restored control plane does not have.
    pub unknown_environment: u64,
}

type GapKey = (Uuid, Uuid, DateTime<Utc>, DateTime<Utc>, String);

/// Step 14, idempotent: a rerun inserts only the rows still missing.
pub async fn write_gaps(pool: &PgPool, rows: &[GapRow]) -> Result<GapsWritten, RestoreReadError> {
    // Validate the entire batch before its first durable write, including
    // callers constructing Break directly rather than using the CLI.
    if rows.iter().any(|row| !row.gap.storable()) {
        return Err(RestoreReadError("restore_gap_invalid"));
    }
    let mut recorded: HashSet<GapKey> = sqlx::query!(
        "/*cp:restore_data_gaps_recorded*/ SELECT project_id,environment_id,from_ts,to_ts,reason FROM public.data_gaps WHERE reason IN ('restore_backup_older_than_replay','journal_new_epoch')"
    )
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|row| (row.project_id, row.environment_id, row.from_ts, row.to_ts, row.reason))
    .collect();
    let mut written = GapsWritten::default();
    for row in rows {
        let reason = row.gap.reason.as_str();
        let key = (
            row.project_id,
            row.environment_id,
            row.gap.from,
            row.gap.to,
            reason.to_owned(),
        );
        if recorded.contains(&key) {
            written.existing += 1;
            continue;
        }
        let inserted = sqlx::query!(
            "/*cp:restore_data_gaps_insert*/ INSERT INTO public.data_gaps (id,project_id,environment_id,from_ts,to_ts,reason) VALUES ($1,$2,$3,$4,$5,$6)",
            Uuid::new_v4(),
            row.project_id,
            row.environment_id,
            row.gap.from,
            row.gap.to,
            reason
        )
        .execute(pool)
        .await;
        match inserted {
            Ok(_) => {
                recorded.insert(key);
                written.inserted += 1;
            }
            // An environment present only in ClickHouse has no parent
            // in the restored control plane. Other constraints must fail.
            Err(error)
                if error
                    .as_database_error()
                    .is_some_and(|e| e.is_foreign_key_violation()) =>
            {
                written.unknown_environment += 1
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(written)
}

//! Drains `registry_copy_outbox` into the copy (ADR-0007 п. 11, 4-06 S13):
//! a `registry_seq` row becomes a `registry/` object, a `lifecycle_seq` row a
//! `lifecycle/` object, including the `user` and `property_key` rows queued
//! since stage 1. A row is deleted only after its object is confirmed in the
//! store, so a crash anywhere repeats the row and [`write_once`] turns the
//! repeat into a byte comparison instead of a second object.
use crate::lifecycle_copy::{CopyError, CopyEvent, CopyStore, RegistryEntry, Written, write_once};
use std::collections::HashMap;
use uuid::Uuid;

/// Rows read per query; a tick may drain several batches up to its limit.
pub const BATCH: i64 = 100;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Drained {
    /// Objects this call put into the store.
    pub written: usize,
    /// Rows whose object was already there with the same bytes.
    pub repeated: usize,
}

/// Stable codes only: neither the row, the object nor an error's source is logged.
#[derive(Debug, thiserror::Error)]
pub enum OutboxError {
    #[error("registry_copy_database")]
    Database(#[source] sqlx::Error),
    /// An outbox row whose registry entry or event is gone: the foreign keys
    /// forbid it, so it means a damaged control plane.
    #[error("registry_copy_source_missing")]
    SourceMissing,
    #[error("{}", .0.code())]
    Copy(CopyError),
}

impl OutboxError {
    pub fn code(&self) -> &'static str {
        match self {
            OutboxError::Database(_) => "registry_copy_database",
            OutboxError::SourceMissing => "registry_copy_source_missing",
            OutboxError::Copy(error) => error.code(),
        }
    }
}

struct OutboxRow {
    id: Uuid,
    registry_seq: Option<i64>,
    lifecycle_seq: Option<i64>,
}

/// Copies up to `limit` rows, oldest first, and stops at the first failure:
/// the rows left behind are retried on the next call and the lag alert
/// (> 5 min) sees them.
pub async fn drain(
    pool: &sqlx::PgPool,
    store: &dyn CopyStore,
    limit: usize,
) -> Result<Drained, OutboxError> {
    let mut drained = Drained::default();
    while drained.written + drained.repeated < limit {
        let room = limit - drained.written - drained.repeated;
        let rows = pending(pool, BATCH.min(i64::try_from(room).unwrap_or(BATCH))).await?;
        if rows.is_empty() {
            break;
        }
        let objects = objects(pool, &rows).await?;
        for (row, (key, body)) in rows.iter().zip(objects) {
            match write_once(store, &key, body)
                .await
                .map_err(OutboxError::Copy)?
            {
                Written::New => drained.written += 1,
                Written::Repeat => drained.repeated += 1,
            }
            done(pool, row.id).await?;
        }
    }
    Ok(drained)
}

async fn pending(pool: &sqlx::PgPool, batch: i64) -> Result<Vec<OutboxRow>, OutboxError> {
    let rows = sqlx::query!("/*cp:runner_copy_outbox_pending*/ SELECT id,registry_seq,lifecycle_seq FROM public.registry_copy_outbox WHERE created_at<=now() ORDER BY id LIMIT $1",batch).fetch_all(pool).await.map_err(OutboxError::Database)?;
    Ok(rows
        .into_iter()
        .map(|row| OutboxRow {
            id: row.id,
            registry_seq: row.registry_seq,
            lifecycle_seq: row.lifecycle_seq,
        })
        .collect())
}

/// The key and body of every row, in the rows' order.
async fn objects(
    pool: &sqlx::PgPool,
    rows: &[OutboxRow],
) -> Result<Vec<(String, Vec<u8>)>, OutboxError> {
    let registry: Vec<i64> = rows.iter().filter_map(|row| row.registry_seq).collect();
    let lifecycle: Vec<i64> = rows.iter().filter_map(|row| row.lifecycle_seq).collect();
    let entries = registry_entries(pool, &registry).await?;
    let events = lifecycle_events(pool, &lifecycle).await?;
    rows.iter()
        .map(|row| {
            let found = match (row.registry_seq, row.lifecycle_seq) {
                (Some(seq), None) => entries.get(&seq).map(|entry| (entry.key(), entry.body())),
                (None, Some(seq)) => events.get(&seq).map(|event| (event.key(), event.body())),
                _ => None,
            };
            found.ok_or(OutboxError::SourceMissing)
        })
        .collect()
}

async fn registry_entries(
    pool: &sqlx::PgPool,
    seqs: &[i64],
) -> Result<HashMap<i64, RegistryEntry>, OutboxError> {
    if seqs.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = sqlx::query!("/*cp:runner_copy_registry_entries*/ SELECT registry_seq,id,kind,organization_id,project_id,user_id,up_to_generation,key_name,fenced_at FROM public.deletion_registry WHERE registry_seq=ANY($1)",seqs).fetch_all(pool).await.map_err(OutboxError::Database)?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let entry = RegistryEntry {
                registry_seq: row.registry_seq,
                id: row.id,
                kind: row.kind,
                organization_id: row.organization_id,
                project_id: row.project_id,
                user_id: row.user_id,
                up_to_generation: row.up_to_generation,
                key_name: row.key_name,
                fenced_at: row.fenced_at,
            };
            (entry.registry_seq, entry)
        })
        .collect())
}

async fn lifecycle_events(
    pool: &sqlx::PgPool,
    seqs: &[i64],
) -> Result<HashMap<i64, CopyEvent>, OutboxError> {
    if seqs.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = sqlx::query!("/*cp:runner_copy_lifecycle_events*/ SELECT lifecycle_seq,target_kind,target_id,deletion_job_id,event,at FROM public.lifecycle_event WHERE lifecycle_seq=ANY($1)",seqs).fetch_all(pool).await.map_err(OutboxError::Database)?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let event = CopyEvent {
                lifecycle_seq: row.lifecycle_seq,
                deletion_job_id: row.deletion_job_id,
                target_kind: row.target_kind,
                target_id: row.target_id,
                event: row.event,
                at: row.at,
            };
            (event.lifecycle_seq, event)
        })
        .collect())
}

async fn done(pool: &sqlx::PgPool, id: Uuid) -> Result<(), OutboxError> {
    sqlx::query!(
        "/*cp:runner_copy_outbox_done*/ DELETE FROM public.registry_copy_outbox WHERE id=$1",
        id
    )
    .execute(pool)
    .await
    .map_err(OutboxError::Database)?;
    Ok(())
}

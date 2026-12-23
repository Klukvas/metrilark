//! `worker_restart` point lookup / bump / reset (R4). No startup DELETE.

use sqlx::PgConnection;
use sqlx::Row;
use thiserror::Error;

use crate::journal::read::Origin;

#[derive(Debug, Error)]
pub enum RestartError {
    #[error("worker_restart sql: {0}")]
    Sql(#[from] sqlx::Error),
    #[error("worker_restart reset refused")]
    ResetRefused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestartState {
    pub restarts: i16,
    pub txid: Option<u64>,
    pub seq: Option<i64>,
}

/// Point lookup of the current epoch row. Missing / other-epoch rows are inert.
pub async fn load(
    conn: &mut PgConnection,
    origin: &Origin,
) -> Result<Option<RestartState>, RestartError> {
    let row = sqlx::query("SELECT txid::text, seq, restarts FROM journal.worker_restart WHERE epoch = $1 AND dataset_id = $2 AND activation_id = $3")
        .bind(origin.epoch)
        .bind(origin.dataset_id)
        .bind(origin.activation_id)
        .fetch_optional(&mut *conn)
        .await?;
    Ok(row.map(|row| {
        let txid: Option<String> = row.try_get(0).expect("txid");
        RestartState {
            txid: txid.map(|t| t.parse().expect("xid8 text")),
            seq: row.try_get(1).expect("seq"),
            restarts: row.try_get(2).expect("restarts"),
        }
    }))
}

/// Bump the counter for the cursor position before processing a packet.
pub async fn bump(
    conn: &mut PgConnection,
    origin: &Origin,
    txid: Option<u64>,
    seq: Option<i64>,
) -> Result<i16, RestartError> {
    let row = sqlx::query("INSERT INTO journal.worker_restart AS w (dataset_id, activation_id, epoch, txid, seq, restarts, updated_at) VALUES ($1, $2, $3, $4::text::xid8, $5, 1, clock_timestamp()) ON CONFLICT (epoch) DO UPDATE SET dataset_id = EXCLUDED.dataset_id, activation_id = EXCLUDED.activation_id, txid = CASE WHEN w.txid IS NOT DISTINCT FROM EXCLUDED.txid AND w.seq IS NOT DISTINCT FROM EXCLUDED.seq THEN w.txid ELSE EXCLUDED.txid END, seq = CASE WHEN w.txid IS NOT DISTINCT FROM EXCLUDED.txid AND w.seq IS NOT DISTINCT FROM EXCLUDED.seq THEN w.seq ELSE EXCLUDED.seq END, restarts = CASE WHEN w.txid IS NOT DISTINCT FROM EXCLUDED.txid AND w.seq IS NOT DISTINCT FROM EXCLUDED.seq THEN w.restarts + 1 ELSE 1 END, updated_at = EXCLUDED.updated_at RETURNING restarts")
        .bind(origin.dataset_id)
        .bind(origin.activation_id)
        .bind(origin.epoch)
        .bind(txid.map(|v| v.to_string()))
        .bind(seq)
        .fetch_one(&mut *conn)
        .await?;
    Ok(row.try_get(0)?)
}

#[cfg(test)]
mod tests {
    #[test]
    fn sources_never_delete_worker_restart() {
        let src = include_str!("restart.rs");
        let code = src.split("#[cfg(test)]").next().expect("code");
        assert!(code.contains("ON CONFLICT (epoch) DO UPDATE"));
        assert!(!code.to_ascii_uppercase().contains("DELETE FROM"));
    }
}

//! Post-COMMIT mirror of the control-plane ledger cursor (cycle step 9).
//!
//! The restore mirror (singleton := rebased cursor, history cleared) is not
//! here: only the restore entrypoint writes it, under the journal `failover`
//! login (`metrilark_ops::restore::journal`, 3-03 handoff п. 3).

use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use thiserror::Error;

use crate::types::{MIRROR_HISTORY, Origin, Position};

#[derive(Debug, Error)]
pub enum MirrorError {
    #[error("mirror sql: {0}")]
    Sql(#[from] sqlx::Error),
    #[error("ledger_position singleton missing")]
    MissingSingleton,
}

pub async fn mirror_position(
    conn: &mut PgConnection,
    origin: &Origin,
    position: Option<Position>,
    at: DateTime<Utc>,
) -> Result<(), MirrorError> {
    let (txid_text, seq) = match position {
        Some(p) => (Some(p.txid.to_string()), Some(p.seq)),
        None => (None, None),
    };
    update_singleton(conn, origin, txid_text.as_deref(), seq, at).await?;
    sqlx::query("INSERT INTO journal.ledger_position_history(dataset_id, activation_id, epoch, txid, seq, at) VALUES($1,$2,$3,$4::xid8,$5,$6)")
        .bind(origin.dataset_id)
        .bind(origin.activation_id)
        .bind(origin.epoch)
        .bind(txid_text)
        .bind(seq)
        .bind(at)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM journal.ledger_position_history WHERE at < now() - ($1::bigint * interval '1 second')")
        .bind(MIRROR_HISTORY.num_seconds())
        .execute(&mut *conn)
        .await?;
    Ok(())
}

async fn update_singleton(
    conn: &mut PgConnection,
    origin: &Origin,
    txid_text: Option<&str>,
    seq: Option<i64>,
    at: DateTime<Utc>,
) -> Result<(), MirrorError> {
    // One-line sqlx::query("…") without a trailing comma: cp_source_checks.
    let updated = sqlx::query("UPDATE journal.ledger_position SET dataset_id=$1, activation_id=$2, epoch=$3, txid=$4::xid8, seq=$5, at=$6 WHERE singleton")
        .bind(origin.dataset_id)
        .bind(origin.activation_id)
        .bind(origin.epoch)
        .bind(txid_text)
        .bind(seq)
        .bind(at)
        .execute(&mut *conn)
        .await?;
    if updated.rows_affected() != 1 {
        return Err(MirrorError::MissingSingleton);
    }
    Ok(())
}

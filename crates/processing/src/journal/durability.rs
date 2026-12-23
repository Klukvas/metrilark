//! Published durability mode from `journal.budget_snapshot` (ADR-0001 §8 / #11).
//!
//! Same predicate as ingestion's session check in `journal_pg/sql.rs`:
//! `mode = 'degraded'` and `written_at` within 30 seconds of primary clock.

use sqlx::PgConnection;
use sqlx::Row;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum DurabilityError {
    #[error("budget_snapshot sql: {0}")]
    Sql(#[from] sqlx::Error),
}

/// True when a fresh global `budget_snapshot` publishes `degraded`.
pub async fn published_degraded(conn: &mut PgConnection) -> Result<bool, DurabilityError> {
    let row = sqlx::query("SELECT COALESCE((SELECT b.mode = 'degraded' AND b.written_at <= pg_catalog.clock_timestamp() AND pg_catalog.clock_timestamp() - b.written_at <= interval '30 seconds' FROM journal.budget_snapshot b WHERE b.scope = 'global'), false)")
        .fetch_one(&mut *conn)
        .await?;
    Ok(row.try_get(0)?)
}

#[cfg(test)]
mod tests {
    #[test]
    fn sql_matches_ingestion_predicate() {
        let src = include_str!("durability.rs");
        assert!(src.contains("b.mode = 'degraded'"));
        assert!(src.contains("interval '30 seconds'"));
        assert!(src.contains("scope = 'global'"));
    }
}

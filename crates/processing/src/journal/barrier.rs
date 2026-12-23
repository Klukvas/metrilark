//! LSN barrier before ClickHouse writes (ADR-0001 §8 step 4).

use sqlx::PgConnection;
use sqlx::Row;
use std::time::{Duration, Instant};
use thiserror::Error;

/// How long to poll for standby flush catch-up.
pub const BARRIER_TIMEOUT: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(5);

#[derive(Debug, Error, PartialEq, Eq)]
pub enum BarrierError {
    #[error("standby_flush_lsn is NULL and degradation is not published")]
    NullLsn,
    #[error("standby flush did not catch up within {BARRIER_TIMEOUT:?}")]
    Timeout,
    #[error("invalid pg_lsn text {0}")]
    BadLsn(String),
}

async fn standby_flush_lsn(conn: &mut PgConnection) -> Result<Option<String>, BarrierError> {
    let row = sqlx::query("SELECT journal.standby_flush_lsn()::text")
        .fetch_one(&mut *conn)
        .await
        .map_err(|e| BarrierError::BadLsn(e.to_string()))?;
    row.try_get(0)
        .map_err(|e| BarrierError::BadLsn(e.to_string()))
}

/// Wait until `journal.standby_flush_lsn() >= target`, or skip when degraded.
pub async fn wait_for_flush(
    conn: &mut PgConnection,
    target: &str,
    degraded: bool,
) -> Result<(), BarrierError> {
    if degraded {
        return Ok(());
    }
    let target_lsn = parse_lsn(target)?;
    let deadline = Instant::now() + BARRIER_TIMEOUT;
    loop {
        let Some(flush) = standby_flush_lsn(conn).await? else {
            return Err(BarrierError::NullLsn);
        };
        let flush_lsn = parse_lsn(&flush)?;
        if flush_lsn >= target_lsn {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(BarrierError::Timeout);
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Fail-closed probe: NULL without degradation.
pub async fn require_flush_lsn(
    conn: &mut PgConnection,
    degraded: bool,
) -> Result<Option<String>, BarrierError> {
    match (standby_flush_lsn(conn).await?, degraded) {
        (None, false) => Err(BarrierError::NullLsn),
        (None, true) => Ok(None),
        (Some(v), _) => Ok(Some(v)),
    }
}

fn parse_lsn(text: &str) -> Result<u64, BarrierError> {
    let (hi, lo) = text
        .split_once('/')
        .ok_or_else(|| BarrierError::BadLsn(text.to_owned()))?;
    let hi = u64::from_str_radix(hi, 16).map_err(|_| BarrierError::BadLsn(text.to_owned()))?;
    let lo = u64::from_str_radix(lo, 16).map_err(|_| BarrierError::BadLsn(text.to_owned()))?;
    Ok((hi << 32) | lo)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_lsn_orders_lexicographic_pg_format() {
        assert!(parse_lsn("0/1000").unwrap() < parse_lsn("0/2000").unwrap());
        assert!(parse_lsn("0/FFFFFFFF").unwrap() < parse_lsn("1/0").unwrap());
    }

    #[test]
    fn null_lsn_is_fail_closed_without_degradation() {
        assert_eq!(
            format!("{}", BarrierError::NullLsn),
            "standby_flush_lsn is NULL and degradation is not published"
        );
    }
}

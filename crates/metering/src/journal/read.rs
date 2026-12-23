//! Journal snapshot and bottom-aware event fetch for the ledger cycle (R3).

use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use sqlx::Row;
use sqlx::postgres::PgRow;
use thiserror::Error;

use crate::types::{
    ACCEPTED_AT_PARTITION_GUARD, CursorPosition, EVENT_BATCH_LIMIT, JournalEvent, Origin, Position,
    TimestampState,
};

#[derive(Debug, Error, PartialEq, Eq)]
pub enum JournalReadError {
    #[error("partial NULL journal cursor")]
    PartialNull,
    #[error("journal meta origin differs from cursor origin")]
    ForeignOrigin { meta_epoch: i32, cursor_epoch: i32 },
    #[error("unknown timestamp_state {0}")]
    UnknownTimestampState(String),
    #[error("journal sql: {0}")]
    Sql(String),
}

impl From<sqlx::Error> for JournalReadError {
    fn from(value: sqlx::Error) -> Self {
        Self::Sql(value.to_string())
    }
}

#[derive(Debug, Clone)]
pub struct JournalHead {
    pub cursor: CursorPosition,
}

/// Which lower-bound SQL shape the ledger cursor C requires (unit-tested).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LowerShape {
    /// C⊥: no `(txid,seq) >` and no time pruning.
    Bottom,
    /// Real C tuple, omit `accepted_at` lower filter (restored_missing / purged row).
    MissingTimestamp,
    /// Real C + `accepted_at >= C.accepted_at − guard`.
    KnownTimestamp,
}

/// Partition safety window used by the known-timestamp shape (ADR-0001 / 2-16).
pub fn accepted_at_lower_bound(cursor_accepted_at: DateTime<Utc>) -> DateTime<Utc> {
    cursor_accepted_at - ACCEPTED_AT_PARTITION_GUARD
}

pub fn lower_shape_for_cursor(
    ledger_cursor: Option<Position>,
    lower_accepted_at: Option<DateTime<Utc>>,
) -> LowerShape {
    match ledger_cursor {
        None => LowerShape::Bottom,
        Some(_) if lower_accepted_at.is_none() => LowerShape::MissingTimestamp,
        Some(_) => LowerShape::KnownTimestamp,
    }
}

pub async fn load_head(conn: &mut PgConnection) -> Result<JournalHead, JournalReadError> {
    let row = sqlx::query("SELECT m.dataset_id, m.activation_id, m.generation, c.dataset_id, c.activation_id, c.epoch, c.timestamp_state, c.txid::text, c.seq, c.accepted_at, c.processed_until FROM journal.journal_meta m CROSS JOIN journal.journal_cursor c")
        .fetch_one(&mut *conn)
        .await?;
    let meta = Origin {
        dataset_id: row.try_get(0)?,
        activation_id: row.try_get(1)?,
        epoch: row.try_get(2)?,
    };
    let cursor_origin = Origin {
        dataset_id: row.try_get(3)?,
        activation_id: row.try_get(4)?,
        epoch: row.try_get(5)?,
    };
    let timestamp_state_raw: String = row.try_get(6)?;
    let state = TimestampState::parse(timestamp_state_raw.as_str())
        .ok_or_else(|| JournalReadError::UnknownTimestampState(timestamp_state_raw.clone()))?;
    let cursor = CursorPosition {
        origin: cursor_origin,
        timestamp_state: state,
        txid: parse_opt_xid(row.try_get(7)?)?,
        seq: row.try_get(8)?,
        accepted_at: row.try_get(9)?,
        processed_until: row.try_get(10)?,
    };
    validate_pair(&cursor)?;
    if meta != cursor.origin {
        return Err(JournalReadError::ForeignOrigin {
            meta_epoch: meta.epoch,
            cursor_epoch: cursor.origin.epoch,
        });
    }
    Ok(JournalHead { cursor })
}

/// Look up `accepted_at` of the ledger lower bound C from the journal row at C.
///
/// Missing row (purged / restored) → `None` → omit only the time predicate.
async fn lower_accepted_at(
    conn: &mut PgConnection,
    lower: Position,
) -> Result<Option<DateTime<Utc>>, JournalReadError> {
    // Keep the sqlx::query("…") literal on one line: cp_source_checks rejects a
    // trailing comma after the string (rustfmt would otherwise wrap it).
    #[rustfmt::skip]
    let row = sqlx::query("SELECT e.accepted_at FROM journal.event e WHERE e.txid = $1::xid8 AND e.seq = $2::bigint")
        .bind(lower.txid.to_string())
        .bind(lower.seq)
        .fetch_optional(&mut *conn)
        .await?;
    Ok(row.map(|r| r.try_get(0)).transpose()?)
}

pub async fn fetch_events(
    conn: &mut PgConnection,
    ledger_cursor: Option<Position>,
    journal: &CursorPosition,
    limit: i64,
) -> Result<Vec<JournalEvent>, JournalReadError> {
    if journal.is_bottom() {
        return Ok(Vec::new());
    }
    let Some(head) = journal.position() else {
        return Ok(Vec::new());
    };
    let limit = limit.min(EVENT_BATCH_LIMIT);
    let lower_at = match ledger_cursor {
        Some(lower) => lower_accepted_at(conn, lower).await?,
        None => None,
    };
    let shape = lower_shape_for_cursor(ledger_cursor, lower_at);
    let rows = match shape {
        LowerShape::Bottom => {
            sqlx::query("SELECT e.txid::text, e.seq, e.accepted_at, e.organization_id, e.environment_id, e.env_kind, e.source_class, e.bill_class, e.tariff_rules_version FROM journal.event e WHERE (e.txid, e.seq) <= ($1::xid8, $2::bigint) ORDER BY e.txid, e.seq LIMIT $3")
                .bind(head.txid.to_string())
                .bind(head.seq)
                .bind(limit)
                .fetch_all(&mut *conn)
                .await?
        }
        LowerShape::MissingTimestamp => {
            let lower = ledger_cursor.ok_or(JournalReadError::PartialNull)?;
            sqlx::query("SELECT e.txid::text, e.seq, e.accepted_at, e.organization_id, e.environment_id, e.env_kind, e.source_class, e.bill_class, e.tariff_rules_version FROM journal.event e WHERE (e.txid, e.seq) > ($1::xid8, $2::bigint) AND (e.txid, e.seq) <= ($3::xid8, $4::bigint) ORDER BY e.txid, e.seq LIMIT $5")
                .bind(lower.txid.to_string())
                .bind(lower.seq)
                .bind(head.txid.to_string())
                .bind(head.seq)
                .bind(limit)
                .fetch_all(&mut *conn)
                .await?
        }
        LowerShape::KnownTimestamp => {
            let lower = ledger_cursor.ok_or(JournalReadError::PartialNull)?;
            // Time predicate is on C (lower bound), never on journal head J.
            let accepted = lower_at.ok_or(JournalReadError::PartialNull)?;
            sqlx::query("SELECT e.txid::text, e.seq, e.accepted_at, e.organization_id, e.environment_id, e.env_kind, e.source_class, e.bill_class, e.tariff_rules_version FROM journal.event e WHERE (e.txid, e.seq) > ($1::xid8, $2::bigint) AND (e.txid, e.seq) <= ($3::xid8, $4::bigint) AND e.accepted_at >= ($5::timestamptz - interval '5 minutes') ORDER BY e.txid, e.seq LIMIT $6")
                .bind(lower.txid.to_string())
                .bind(lower.seq)
                .bind(head.txid.to_string())
                .bind(head.seq)
                .bind(accepted)
                .bind(limit)
                .fetch_all(&mut *conn)
                .await?
        }
    };
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(decode_event(&row)?);
    }
    Ok(out)
}

fn validate_pair(cursor: &CursorPosition) -> Result<(), JournalReadError> {
    match (cursor.txid, cursor.seq) {
        (None, None) if cursor.timestamp_state == TimestampState::Bottom => Ok(()),
        (Some(_), Some(_)) => Ok(()),
        _ => Err(JournalReadError::PartialNull),
    }
}

fn decode_event(row: &PgRow) -> Result<JournalEvent, JournalReadError> {
    Ok(JournalEvent {
        txid: parse_xid(row.try_get::<String, _>(0)?)?,
        seq: row.try_get(1)?,
        accepted_at: row.try_get(2)?,
        organization_id: row.try_get(3)?,
        environment_id: row.try_get(4)?,
        env_kind_code: row.try_get(5)?,
        source_class_code: row.try_get(6)?,
        bill_class_code: row.try_get(7)?,
        tariff_rules_version: row.try_get(8)?,
    })
}

fn parse_xid(text: String) -> Result<u64, JournalReadError> {
    text.parse().map_err(|_| JournalReadError::PartialNull)
}

fn parse_opt_xid(text: Option<String>) -> Result<Option<u64>, JournalReadError> {
    text.map(parse_xid).transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn pos(txid: u64, seq: i64) -> Position {
        Position { txid, seq }
    }

    #[test]
    fn bottom_omits_lower_and_time() {
        assert_eq!(lower_shape_for_cursor(None, None), LowerShape::Bottom);
        assert_eq!(
            lower_shape_for_cursor(None, Some(Utc::now())),
            LowerShape::Bottom
        );
    }

    #[test]
    fn missing_lower_accepted_at_omits_only_time() {
        assert_eq!(
            lower_shape_for_cursor(Some(pos(10, 1)), None),
            LowerShape::MissingTimestamp
        );
    }

    #[test]
    fn known_lower_accepted_at_uses_five_minute_guard() {
        let at = Utc::now();
        assert_eq!(
            lower_shape_for_cursor(Some(pos(10, 1)), Some(at)),
            LowerShape::KnownTimestamp
        );
        assert_eq!(
            accepted_at_lower_bound(at),
            at - chrono::Duration::minutes(5)
        );
        assert_eq!(ACCEPTED_AT_PARTITION_GUARD, chrono::Duration::minutes(5));
    }

    #[test]
    fn lag_catchup_fails_when_time_predicate_uses_journal_head() {
        // Reproduces the S3 review bug: filter by J.accepted_at after CP lag.
        let c_accepted = Utc::now() - chrono::Duration::minutes(10);
        let j_accepted = Utc::now();
        let next_event_at = c_accepted + chrono::Duration::minutes(1);

        let buggy_floor = j_accepted - chrono::Duration::minutes(5);
        assert!(
            next_event_at < buggy_floor,
            "old J-based floor must exclude the next row after a 10 min lag"
        );

        let correct_floor = accepted_at_lower_bound(c_accepted);
        assert!(
            next_event_at >= correct_floor,
            "C-based floor must keep the lagged tail visible"
        );
    }

    #[test]
    fn foreign_origin_is_distinct_from_partial_null() {
        assert_ne!(
            JournalReadError::ForeignOrigin {
                meta_epoch: 1,
                cursor_epoch: 2
            }
            .to_string(),
            JournalReadError::PartialNull.to_string()
        );
        let _ = Uuid::nil();
    }
}

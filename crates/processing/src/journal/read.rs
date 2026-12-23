//! Bottom-aware journal read (ADR-0001 §8 / R3).

use chrono::{DateTime, Duration, Utc};
use sqlx::PgConnection;
use sqlx::Row;
use sqlx::postgres::PgRow;
use thiserror::Error;
use uuid::Uuid;

use crate::mapping::{BillClass, EnvKind, JournalEvent, SourceClass};

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ReadError {
    #[error("partial NULL journal cursor position")]
    PartialNull,
    #[error("unbound or foreign cursor origin")]
    ForeignOrigin,
    #[error("unknown timestamp_state {0}")]
    UnknownTimestampState(String),
    #[error("journal read sql: {0}")]
    Sql(String),
}

impl From<sqlx::Error> for ReadError {
    fn from(value: sqlx::Error) -> Self {
        Self::Sql(value.to_string())
    }
}

/// Cursor timestamp marker (data-model `journal_cursor.timestamp_state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimestampState {
    Bottom,
    Known,
    RestoredMissing,
}

impl TimestampState {
    pub fn parse(raw: &str) -> Result<Self, ReadError> {
        match raw {
            "bottom" => Ok(Self::Bottom),
            "known" => Ok(Self::Known),
            "restored_missing" => Ok(Self::RestoredMissing),
            other => Err(ReadError::UnknownTimestampState(other.to_owned())),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    pub dataset_id: Uuid,
    pub activation_id: Uuid,
    pub epoch: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorPosition {
    pub origin: Origin,
    pub timestamp_state: TimestampState,
    pub txid: Option<u64>,
    pub seq: Option<i64>,
    pub accepted_at: Option<DateTime<Utc>>,
    pub processed_until: Option<DateTime<Utc>>,
    pub registry_seq: i64,
}

impl CursorPosition {
    pub fn validate_pair(&self) -> Result<(), ReadError> {
        match (self.txid, self.seq) {
            (None, None) => {
                if self.timestamp_state != TimestampState::Bottom {
                    return Err(ReadError::PartialNull);
                }
                Ok(())
            }
            (Some(t), Some(s)) if t > 0 && s > 0 => Ok(()),
            _ => Err(ReadError::PartialNull),
        }
    }

    pub fn is_bottom(&self) -> bool {
        self.timestamp_state == TimestampState::Bottom && self.txid.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HighwaterView {
    pub origin: Origin,
    pub txid: Option<u64>,
    pub seq: Option<i64>,
    pub exposure_txid: Option<u64>,
    pub exposure_seq: Option<i64>,
    pub qualified_floor_p: Option<DateTime<Utc>>,
    pub exposure_state: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotMeta {
    pub t_k: DateTime<Utc>,
    pub horizon: u64,
    pub xmax: u64,
    pub flush_lsn: String,
    pub meta: Origin,
    pub cursor: CursorPosition,
    pub highwater: HighwaterView,
}

/// Owned event row loaded from the journal for mapping.
#[derive(Debug, Clone)]
pub struct LoadedEvent {
    pub organization_id: Uuid,
    pub project_id: Uuid,
    pub environment_id: Uuid,
    pub generation: u64,
    pub source_class: SourceClass,
    pub event_id: String,
    pub accepted_at: DateTime<Utc>,
    pub analytic_date: chrono::NaiveDate,
    pub batch_index: u16,
    pub journal_epoch: u32,
    pub journal_txid: u64,
    pub journal_seq: i64,
    pub schema_version: u8,
    pub cleaner_version: u16,
    pub payload_format: u16,
    pub late: bool,
    pub clock_skew: bool,
    pub has_business_key: bool,
    pub env_kind: EnvKind,
    pub bill_class: BillClass,
    pub record_bytes: u32,
    pub payload: Vec<u8>,
}

impl LoadedEvent {
    pub fn as_journal_event(&self) -> JournalEvent<'_> {
        JournalEvent {
            organization_id: self.organization_id,
            project_id: self.project_id,
            environment_id: self.environment_id,
            generation: self.generation,
            source_class: self.source_class,
            event_id: &self.event_id,
            accepted_at: self.accepted_at,
            analytic_date: self.analytic_date,
            batch_index: self.batch_index,
            journal_epoch: self.journal_epoch,
            journal_txid: self.journal_txid,
            journal_seq: self.journal_seq,
            schema_version: self.schema_version,
            cleaner_version: self.cleaner_version,
            payload_format: self.payload_format,
            late: self.late,
            clock_skew: self.clock_skew,
            has_business_key: self.has_business_key,
            env_kind: self.env_kind,
            bill_class: self.bill_class,
            payload: &self.payload,
        }
    }
}

/// Which lower-bound SQL shape the cursor requires (unit-tested).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LowerShape {
    /// ⊥: no `(txid,seq) >` and no time pruning.
    Bottom,
    /// Real tuple, omit `accepted_at` lower filter.
    MissingTimestamp,
    /// Real tuple + `accepted_at >= cursor_accepted_at − 5 min`.
    KnownTimestamp,
}

pub fn lower_shape(cursor: &CursorPosition) -> Result<LowerShape, ReadError> {
    cursor.validate_pair()?;
    Ok(match cursor.timestamp_state {
        TimestampState::Bottom => LowerShape::Bottom,
        TimestampState::RestoredMissing => LowerShape::MissingTimestamp,
        TimestampState::Known if cursor.accepted_at.is_none() => LowerShape::MissingTimestamp,
        TimestampState::Known => LowerShape::KnownTimestamp,
    })
}

/// SQL fragments for the three R3 shapes (no invented timestamps).
pub fn event_select_sql(shape: LowerShape) -> &'static str {
    match shape {
        LowerShape::Bottom => {
            "SELECT e.txid::text, e.seq, e.accepted_at, e.organization_id, e.project_id, e.environment_id, e.generation, e.source_class, e.event_id, e.analytic_date, e.batch_index, e.schema_version, e.cleaner_version, e.payload_format, e.late, e.clock_skew, e.has_business_key, e.env_kind, e.bill_class, e.record_bytes, e.payload FROM journal.event e WHERE e.txid < $1::xid8 ORDER BY e.txid, e.seq LIMIT $2"
        }
        LowerShape::MissingTimestamp => {
            "SELECT e.txid::text, e.seq, e.accepted_at, e.organization_id, e.project_id, e.environment_id, e.generation, e.source_class, e.event_id, e.analytic_date, e.batch_index, e.schema_version, e.cleaner_version, e.payload_format, e.late, e.clock_skew, e.has_business_key, e.env_kind, e.bill_class, e.record_bytes, e.payload FROM journal.event e WHERE (e.txid, e.seq) > ($3::xid8, $4::bigint) AND e.txid < $1::xid8 ORDER BY e.txid, e.seq LIMIT $2"
        }
        LowerShape::KnownTimestamp => {
            "SELECT e.txid::text, e.seq, e.accepted_at, e.organization_id, e.project_id, e.environment_id, e.generation, e.source_class, e.event_id, e.analytic_date, e.batch_index, e.schema_version, e.cleaner_version, e.payload_format, e.late, e.clock_skew, e.has_business_key, e.env_kind, e.bill_class, e.record_bytes, e.payload FROM journal.event e WHERE (e.txid, e.seq) > ($3::xid8, $4::bigint) AND e.txid < $1::xid8 AND e.accepted_at >= ($5::timestamptz - interval '5 minutes') ORDER BY e.txid, e.seq LIMIT $2"
        }
    }
}

/// Open the §8 read snapshot: `T_k` is taken **before** `BEGIN`.
pub async fn open_snapshot(conn: &mut PgConnection) -> Result<SnapshotMeta, ReadError> {
    let row = sqlx::query("SELECT pg_catalog.clock_timestamp()")
        .fetch_one(&mut *conn)
        .await?;
    let t_k: DateTime<Utc> = crate::clock::override_or(row.try_get(0)?);
    sqlx::query("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *conn)
        .await?;
    let result = load_snapshot_body(conn, t_k).await;
    if result.is_err() {
        let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
    }
    result
}

async fn load_snapshot_body(
    conn: &mut PgConnection,
    t_k: DateTime<Utc>,
) -> Result<SnapshotMeta, ReadError> {
    let row = sqlx::query("SELECT pg_catalog.pg_snapshot_xmin(pg_catalog.pg_current_snapshot())::text, pg_catalog.pg_snapshot_xmax(pg_catalog.pg_current_snapshot())::text, pg_catalog.pg_current_wal_flush_lsn()::text, m.dataset_id, m.activation_id, m.generation, c.dataset_id, c.activation_id, c.epoch, c.timestamp_state, c.txid::text, c.seq, c.accepted_at, c.processed_until, c.registry_seq, h.dataset_id, h.origin_activation_id, h.epoch, h.txid::text, h.seq, h.exposure_txid::text, h.exposure_seq, h.qualified_floor_p, h.exposure_state FROM journal.journal_meta m CROSS JOIN journal.journal_cursor c CROSS JOIN journal.processing_highwater h")
    .fetch_one(&mut *conn)
    .await?;

    let horizon = parse_xid(row.try_get::<String, _>(0)?)?;
    let xmax = parse_xid(row.try_get::<String, _>(1)?)?;
    let flush_lsn: String = row.try_get(2)?;
    let meta = Origin {
        dataset_id: row.try_get(3)?,
        activation_id: row.try_get(4)?,
        epoch: row.try_get(5)?,
    };
    let cursor_origin = Origin {
        dataset_id: row.try_get(6)?,
        activation_id: row.try_get(7)?,
        epoch: row.try_get(8)?,
    };
    let state = TimestampState::parse(row.try_get::<String, _>(9)?.as_str())?;
    let cursor = CursorPosition {
        origin: cursor_origin,
        timestamp_state: state,
        txid: parse_opt_xid(row.try_get(10)?)?,
        seq: row.try_get(11)?,
        accepted_at: row.try_get(12)?,
        processed_until: row.try_get(13)?,
        registry_seq: row.try_get(14)?,
    };
    cursor.validate_pair()?;
    let high_origin = Origin {
        dataset_id: row.try_get(15)?,
        activation_id: row.try_get(16)?,
        epoch: row.try_get(17)?,
    };
    // ADR-0001 §8 / 0-37: unbound, foreign or sibling origin (same dataset,
    // different activation/epoch) closes the cycle — full Origin equality.
    validate_snapshot_origins(&meta, &cursor.origin, &high_origin)?;
    let highwater = HighwaterView {
        origin: high_origin,
        txid: parse_opt_xid(row.try_get(18)?)?,
        seq: row.try_get(19)?,
        exposure_txid: parse_opt_xid(row.try_get(20)?)?,
        exposure_seq: row.try_get(21)?,
        qualified_floor_p: row.try_get(22)?,
        exposure_state: row.try_get(23)?,
    };
    Ok(SnapshotMeta {
        t_k,
        horizon,
        xmax,
        flush_lsn,
        meta,
        cursor,
        highwater,
    })
}

pub async fn close_snapshot(conn: &mut PgConnection) -> Result<(), ReadError> {
    sqlx::query("COMMIT").execute(&mut *conn).await?;
    Ok(())
}

/// Fetch up to `limit` events below `horizon` with the cursor's R3 shape.
pub async fn fetch_events(
    conn: &mut PgConnection,
    cursor: &CursorPosition,
    horizon: u64,
    epoch: u32,
    limit: i64,
) -> Result<Vec<LoadedEvent>, ReadError> {
    let shape = lower_shape(cursor)?;
    let rows = match shape {
        LowerShape::Bottom => {
            sqlx::query("SELECT e.txid::text, e.seq, e.accepted_at, e.organization_id, e.project_id, e.environment_id, e.generation, e.source_class, e.event_id, e.analytic_date, e.batch_index, e.schema_version, e.cleaner_version, e.payload_format, e.late, e.clock_skew, e.has_business_key, e.env_kind, e.bill_class, e.record_bytes, e.payload FROM journal.event e WHERE e.txid < $1::xid8 ORDER BY e.txid, e.seq LIMIT $2")
                .bind(horizon.to_string())
                .bind(limit)
                .fetch_all(&mut *conn)
                .await?
        }
        LowerShape::MissingTimestamp => {
            let (txid, seq) = cursor_tuple(cursor)?;
            sqlx::query("SELECT e.txid::text, e.seq, e.accepted_at, e.organization_id, e.project_id, e.environment_id, e.generation, e.source_class, e.event_id, e.analytic_date, e.batch_index, e.schema_version, e.cleaner_version, e.payload_format, e.late, e.clock_skew, e.has_business_key, e.env_kind, e.bill_class, e.record_bytes, e.payload FROM journal.event e WHERE (e.txid, e.seq) > ($3::xid8, $4::bigint) AND e.txid < $1::xid8 ORDER BY e.txid, e.seq LIMIT $2")
                .bind(horizon.to_string())
                .bind(limit)
                .bind(txid.to_string())
                .bind(seq)
                .fetch_all(&mut *conn)
                .await?
        }
        LowerShape::KnownTimestamp => {
            let (txid, seq) = cursor_tuple(cursor)?;
            let accepted = cursor.accepted_at.ok_or(ReadError::PartialNull)?;
            sqlx::query("SELECT e.txid::text, e.seq, e.accepted_at, e.organization_id, e.project_id, e.environment_id, e.generation, e.source_class, e.event_id, e.analytic_date, e.batch_index, e.schema_version, e.cleaner_version, e.payload_format, e.late, e.clock_skew, e.has_business_key, e.env_kind, e.bill_class, e.record_bytes, e.payload FROM journal.event e WHERE (e.txid, e.seq) > ($3::xid8, $4::bigint) AND e.txid < $1::xid8 AND e.accepted_at >= ($5::timestamptz - interval '5 minutes') ORDER BY e.txid, e.seq LIMIT $2")
                .bind(horizon.to_string())
                .bind(limit)
                .bind(txid.to_string())
                .bind(seq)
                .bind(accepted)
                .fetch_all(&mut *conn)
                .await?
        }
    };
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(decode_event(&row, epoch)?);
    }
    Ok(out)
}

fn cursor_tuple(cursor: &CursorPosition) -> Result<(u64, i64), ReadError> {
    match (cursor.txid, cursor.seq) {
        (Some(t), Some(s)) => Ok((t, s)),
        _ => Err(ReadError::PartialNull),
    }
}

fn decode_event(row: &PgRow, epoch: u32) -> Result<LoadedEvent, ReadError> {
    let txid = parse_xid(row.try_get::<String, _>(0)?)?;
    let source = row.try_get::<i16, _>(7)?;
    let env = row.try_get::<i16, _>(17)?;
    let bill = row.try_get::<i16, _>(18)?;
    Ok(LoadedEvent {
        journal_txid: txid,
        journal_seq: row.try_get(1)?,
        accepted_at: row.try_get(2)?,
        organization_id: row.try_get(3)?,
        project_id: row.try_get(4)?,
        environment_id: row.try_get(5)?,
        generation: row.try_get::<i64, _>(6)? as u64,
        source_class: SourceClass::from_code(source)
            .ok_or_else(|| ReadError::Sql(format!("bad source_class {source}")))?,
        event_id: row.try_get(8)?,
        analytic_date: row.try_get(9)?,
        batch_index: row.try_get::<i16, _>(10)? as u16,
        schema_version: row.try_get::<i16, _>(11)? as u8,
        cleaner_version: row.try_get::<i16, _>(12)? as u16,
        payload_format: row.try_get::<i16, _>(13)? as u16,
        late: row.try_get(14)?,
        clock_skew: row.try_get(15)?,
        has_business_key: row.try_get(16)?,
        env_kind: EnvKind::from_code(env)
            .ok_or_else(|| ReadError::Sql(format!("bad env_kind {env}")))?,
        bill_class: BillClass::from_code(bill)
            .ok_or_else(|| ReadError::Sql(format!("bad bill_class {bill}")))?,
        record_bytes: row.try_get::<i32, _>(19)? as u32,
        payload: row.try_get(20)?,
        journal_epoch: epoch,
    })
}

fn parse_xid(text: String) -> Result<u64, ReadError> {
    text.parse()
        .map_err(|_| ReadError::Sql(format!("bad xid8 {text}")))
}

fn parse_opt_xid(text: Option<String>) -> Result<Option<u64>, ReadError> {
    text.map(parse_xid).transpose()
}

/// Partition safety window used by the known-timestamp shape.
pub fn accepted_at_lower_bound(cursor_accepted_at: DateTime<Utc>) -> DateTime<Utc> {
    cursor_accepted_at - Duration::minutes(5)
}

/// Cursor and highwater must carry the active meta origin; sibling/foreign → CLOSED.
pub fn validate_snapshot_origins(
    meta: &Origin,
    cursor: &Origin,
    highwater: &Origin,
) -> Result<(), ReadError> {
    if cursor != meta || highwater != meta {
        return Err(ReadError::ForeignOrigin);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bottom() -> CursorPosition {
        CursorPosition {
            origin: Origin {
                dataset_id: Uuid::nil(),
                activation_id: Uuid::nil(),
                epoch: 1,
            },
            timestamp_state: TimestampState::Bottom,
            txid: None,
            seq: None,
            accepted_at: None,
            processed_until: None,
            registry_seq: 0,
        }
    }

    fn known(at: DateTime<Utc>) -> CursorPosition {
        CursorPosition {
            timestamp_state: TimestampState::Known,
            txid: Some(10),
            seq: Some(10),
            accepted_at: Some(at),
            ..bottom()
        }
    }

    fn restored() -> CursorPosition {
        CursorPosition {
            timestamp_state: TimestampState::RestoredMissing,
            txid: Some(10),
            seq: Some(10),
            accepted_at: None,
            ..bottom()
        }
    }

    #[test]
    fn bottom_shape_has_no_lower_tuple_or_time_predicate() {
        let sql = event_select_sql(LowerShape::Bottom);
        assert!(!sql.contains("(e.txid, e.seq) >"));
        assert!(!sql.contains("accepted_at >="));
        assert!(sql.contains("e.txid < $1::xid8"));
        assert_eq!(lower_shape(&bottom()).unwrap(), LowerShape::Bottom);
    }

    #[test]
    fn restored_missing_keeps_tuple_omits_time() {
        let sql = event_select_sql(LowerShape::MissingTimestamp);
        assert!(sql.contains("(e.txid, e.seq) >"));
        assert!(!sql.contains("accepted_at >="));
        assert_eq!(
            lower_shape(&restored()).unwrap(),
            LowerShape::MissingTimestamp
        );
    }

    #[test]
    fn known_timestamp_uses_five_minute_window() {
        let at = Utc::now();
        let sql = event_select_sql(LowerShape::KnownTimestamp);
        assert!(sql.contains("(e.txid, e.seq) >"));
        assert!(sql.contains("interval '5 minutes'"));
        assert_eq!(lower_shape(&known(at)).unwrap(), LowerShape::KnownTimestamp);
        assert_eq!(accepted_at_lower_bound(at), at - Duration::minutes(5));
    }

    #[test]
    fn partial_null_is_closed() {
        let bad = CursorPosition {
            txid: Some(1),
            seq: None,
            ..bottom()
        };
        assert_eq!(lower_shape(&bad), Err(ReadError::PartialNull));
    }

    fn meta() -> Origin {
        Origin {
            dataset_id: Uuid::from_u128(1),
            activation_id: Uuid::from_u128(2),
            epoch: 1,
        }
    }

    #[test]
    fn foreign_cursor_dataset_is_closed() {
        let m = meta();
        let mut cursor = m.clone();
        cursor.dataset_id = Uuid::from_u128(99);
        assert_eq!(
            validate_snapshot_origins(&m, &cursor, &m),
            Err(ReadError::ForeignOrigin)
        );
    }

    #[test]
    fn sibling_cursor_activation_same_dataset_is_closed() {
        let m = meta();
        let mut cursor = m.clone();
        cursor.activation_id = Uuid::from_u128(3);
        assert_eq!(
            validate_snapshot_origins(&m, &cursor, &m),
            Err(ReadError::ForeignOrigin)
        );
    }

    #[test]
    fn foreign_highwater_dataset_is_closed() {
        let m = meta();
        let mut high = m.clone();
        high.dataset_id = Uuid::from_u128(99);
        assert_eq!(
            validate_snapshot_origins(&m, &m, &high),
            Err(ReadError::ForeignOrigin)
        );
    }

    #[test]
    fn sibling_highwater_activation_same_dataset_is_closed() {
        let m = meta();
        let mut high = m.clone();
        high.activation_id = Uuid::from_u128(7);
        assert_eq!(
            validate_snapshot_origins(&m, &m, &high),
            Err(ReadError::ForeignOrigin)
        );
    }

    #[test]
    fn highwater_epoch_mismatch_is_closed() {
        let m = meta();
        let mut high = m.clone();
        high.epoch = 2;
        assert_eq!(
            validate_snapshot_origins(&m, &m, &high),
            Err(ReadError::ForeignOrigin)
        );
    }

    #[test]
    fn matching_origins_are_accepted() {
        let m = meta();
        assert_eq!(validate_snapshot_origins(&m, &m, &m), Ok(()));
    }
}

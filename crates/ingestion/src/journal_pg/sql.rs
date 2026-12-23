//! Every statement of the ingest transaction: literal SQL, bind-only values.
//! The exact texts are registered in `scripts/ci/journal_policy.json`
//! (`writer_queries`) and checked by `scripts/ci/cp_source_checks.py`.
use super::keys::Window;
use super::types::{
    BusinessGroup, BusinessKeyInsert, EventGroup, EventKeyInsert, RecordInsert, StoredBusinessKey,
    StoredEventKey,
};
use chrono::{DateTime, Utc};
use sqlx::Error;
use sqlx::PgPool;
use sqlx::Row as _;
use sqlx::pool::PoolConnection;
use uuid::Uuid;

type Connection = PoolConnection<sqlx::Postgres>;

pub(crate) async fn begin(connection: &mut Connection) -> Result<(), Error> {
    sqlx::query("BEGIN ISOLATION LEVEL READ COMMITTED, READ WRITE")
        .execute(&mut **connection)
        .await?;
    Ok(())
}

/// `SET LOCAL statement_timeout = '5s'`; returns the effective value.
pub(crate) async fn local_statement_timeout(connection: &mut Connection) -> Result<String, Error> {
    let row = sqlx::query("SELECT pg_catalog.set_config('statement_timeout', '5s', true)")
        .fetch_one(&mut **connection)
        .await?;
    row.try_get(0)
}

/// `SET LOCAL statement_timeout = 0` immediately before COMMIT; returns the value.
pub(crate) async fn clear_statement_timeout(connection: &mut Connection) -> Result<String, Error> {
    let row = sqlx::query("SELECT pg_catalog.set_config('statement_timeout', '0', true)")
        .fetch_one(&mut **connection)
        .await?;
    row.try_get(0)
}

pub(crate) async fn lock_keys(
    connection: &mut Connection,
    hashes: &[i64],
) -> Result<DateTime<Utc>, Error> {
    let row = sqlx::query("SELECT journal.lock_keys($1::bigint[])")
        .bind(hashes.to_vec())
        .fetch_one(&mut **connection)
        .await?;
    row.try_get(0)
}

/// Journal origin, the session settings the writer contract depends on and
/// the published durability mode (fresh READ COMMITTED, after the locks).
#[derive(Debug)]
pub(crate) struct Session {
    pub dataset_id: Uuid,
    pub activation_id: Uuid,
    pub epoch: i32,
    pub phase: String,
    pub backend_pid: i32,
    pub session_user: String,
    pub settings: [(&'static str, String); 11],
    /// Global budget snapshot says `degraded` and is at most 30 s old by the
    /// primary clock (ADR-0001 §9); a missing, stale, future-dated or
    /// `synchronous` row is false and keeps the barrier.
    pub published_degraded: bool,
    /// Sticky privacy close (Q1). The writer sees the flag and refuses.
    pub admission_closed: bool,
}

/// The actual LOGIN of every ingest session.
pub(crate) const SESSION_USER: &str = "ingest_writer";

/// Checked after lock_keys (no statement may precede it); a wrong value there
/// still refuses the transaction before any write.
pub(crate) const SESSION_SETTINGS: [(&str, &str); 11] = [
    ("transaction_isolation", "read committed"),
    ("synchronous_commit", "on"),
    ("statement_timeout", "5s"),
    // Role default (reset_val) is 0 by ADR-0001 §7; only the LOCAL value is 5 s.
    ("statement_timeout_role", "0"),
    ("lock_timeout", "2s"),
    ("transaction_timeout", "8s"),
    ("idle_in_transaction_session_timeout", "5s"),
    ("plan_cache_mode", "force_custom_plan"),
    ("TimeZone", "UTC"),
    ("jit", "off"),
    // 2-40: a future journal_maint row policy must not run as this LOGIN.
    ("row_security", "off"),
];

pub(crate) async fn session(connection: &mut Connection) -> Result<Option<Session>, Error> {
    let Some(row) = sqlx::query("SELECT m.dataset_id, m.activation_id, m.epoch, m.phase, pg_catalog.pg_backend_pid(), session_user::text, pg_catalog.current_setting('transaction_isolation'), pg_catalog.current_setting('synchronous_commit'), pg_catalog.current_setting('statement_timeout'), (SELECT s.reset_val FROM pg_catalog.pg_settings s WHERE s.name = 'statement_timeout'), pg_catalog.current_setting('lock_timeout'), pg_catalog.current_setting('transaction_timeout'), pg_catalog.current_setting('idle_in_transaction_session_timeout'), pg_catalog.current_setting('plan_cache_mode'), pg_catalog.current_setting('TimeZone'), pg_catalog.current_setting('jit'), pg_catalog.current_setting('row_security'), COALESCE((SELECT b.mode = 'degraded' AND b.written_at <= pg_catalog.clock_timestamp() AND pg_catalog.clock_timestamp() - b.written_at <= interval '30 seconds' FROM journal.budget_snapshot b WHERE b.scope = 'global'), false), m.privacy_closed_at IS NOT NULL FROM journal.journal_meta m")
        .fetch_optional(&mut **connection)
        .await?
    else {
        return Ok(None);
    };
    let mut settings = SESSION_SETTINGS.map(|(name, _)| (name, String::new()));
    for (index, setting) in settings.iter_mut().enumerate() {
        setting.1 = row.try_get(index + 6)?;
    }
    Ok(Some(Session {
        dataset_id: row.try_get(0)?,
        activation_id: row.try_get(1)?,
        epoch: row.try_get(2)?,
        phase: row.try_get(3)?,
        backend_pid: row.try_get(4)?,
        session_user: row.try_get(5)?,
        settings,
        published_degraded: row.try_get(6 + SESSION_SETTINGS.len())?,
        admission_closed: row.try_get(7 + SESSION_SETTINGS.len())?,
    }))
}

pub(crate) async fn event_lookup(
    connection: &mut Connection,
    group: &EventGroup,
    window: Window,
) -> Result<Vec<StoredEventKey>, Error> {
    let rows = sqlx::query("SELECT k.environment_id, k.source_class, k.event_id, k.accepted_at, k.organization_id, k.fp_tag, k.kid, k.fp_v, k.cleaner_version FROM journal.dedup_event_key k WHERE k.environment_id = $1 AND k.source_class = $2 AND k.event_id = ANY($3::text[]) AND k.accepted_at >= $4::timestamptz AND k.accepted_at < $5::timestamptz")
        .bind(group.environment_id)
        .bind(group.source_class)
        .bind(group.event_ids.clone())
        .bind(window.lower)
        .bind(window.upper)
        .fetch_all(&mut **connection)
        .await?;
    rows.iter()
        .map(|row| {
            Ok(StoredEventKey {
                environment_id: row.try_get(0)?,
                source_class: row.try_get(1)?,
                event_id: row.try_get(2)?,
                accepted_at: row.try_get(3)?,
                organization_id: row.try_get(4)?,
                fp_tag: row.try_get(5)?,
                kid: row.try_get(6)?,
                fp_v: row.try_get(7)?,
                cleaner_version: row.try_get(8)?,
            })
        })
        .collect()
}

/// Tags of every live kid in one ANY; no predicate on the stored kid and no
/// Cartesian `name = ANY(..)`: one statement per `(environment_id, name)`.
pub(crate) async fn business_lookup(
    connection: &mut Connection,
    group: &BusinessGroup,
    window: Window,
) -> Result<Vec<StoredBusinessKey>, Error> {
    let tags: Vec<Vec<u8>> = group.tags.iter().map(|tag| tag.to_vec()).collect();
    let rows = sqlx::query("SELECT k.environment_id, k.name, k.bk_tag, k.kid, k.accepted_at, k.organization_id, k.original_event_id FROM journal.dedup_business_key k WHERE k.environment_id = $1 AND k.name = $2 AND k.bk_tag = ANY($3::bytea[]) AND k.accepted_at >= $4::timestamptz AND k.accepted_at < $5::timestamptz")
        .bind(group.environment_id)
        .bind(group.name.clone())
        .bind(tags)
        .bind(window.lower)
        .bind(window.upper)
        .fetch_all(&mut **connection)
        .await?;
    rows.iter()
        .map(|row| {
            Ok(StoredBusinessKey {
                environment_id: row.try_get(0)?,
                name: row.try_get(1)?,
                bk_tag: row.try_get(2)?,
                kid: row.try_get(3)?,
                accepted_at: row.try_get(4)?,
                organization_id: row.try_get(5)?,
                original_event_id: row.try_get(6)?,
            })
        })
        .collect()
}

pub(crate) async fn insert_event_keys(
    connection: &mut Connection,
    received_at: DateTime<Utc>,
    keys: &[EventKeyInsert],
) -> Result<u64, Error> {
    sqlx::query("INSERT INTO journal.dedup_event_key (environment_id, source_class, event_id, accepted_at, organization_id, fp_tag, kid, fp_v, cleaner_version) SELECT k.environment_id, k.source_class, k.event_id, $1::timestamptz, k.organization_id, k.fp_tag, k.kid, k.fp_v, k.cleaner_version FROM unnest($2::uuid[], $3::smallint[], $4::text[], $5::uuid[], $6::bytea[], $7::smallint[], $8::smallint[], $9::smallint[]) AS k(environment_id, source_class, event_id, organization_id, fp_tag, kid, fp_v, cleaner_version)")
        .bind(received_at)
        .bind(keys.iter().map(|k| k.environment_id).collect::<Vec<_>>())
        .bind(keys.iter().map(|k| k.source_class).collect::<Vec<_>>())
        .bind(keys.iter().map(|k| k.event_id.clone()).collect::<Vec<_>>())
        .bind(keys.iter().map(|k| k.organization_id).collect::<Vec<_>>())
        .bind(keys.iter().map(|k| k.fp_tag.to_vec()).collect::<Vec<_>>())
        .bind(keys.iter().map(|k| k.kid).collect::<Vec<_>>())
        .bind(keys.iter().map(|k| k.fp_v).collect::<Vec<_>>())
        .bind(keys.iter().map(|k| k.cleaner_version).collect::<Vec<_>>())
        .execute(&mut **connection)
        .await
        .map(|done| done.rows_affected())
}

pub(crate) async fn insert_business_keys(
    connection: &mut Connection,
    received_at: DateTime<Utc>,
    keys: &[BusinessKeyInsert],
) -> Result<u64, Error> {
    sqlx::query("INSERT INTO journal.dedup_business_key (environment_id, name, bk_tag, kid, accepted_at, organization_id, original_event_id) SELECT k.environment_id, k.name, k.bk_tag, k.kid, $1::timestamptz, k.organization_id, k.original_event_id FROM unnest($2::uuid[], $3::text[], $4::bytea[], $5::smallint[], $6::uuid[], $7::text[]) AS k(environment_id, name, bk_tag, kid, organization_id, original_event_id)")
        .bind(received_at)
        .bind(keys.iter().map(|k| k.environment_id).collect::<Vec<_>>())
        .bind(keys.iter().map(|k| k.name.clone()).collect::<Vec<_>>())
        .bind(keys.iter().map(|k| k.bk_tag.to_vec()).collect::<Vec<_>>())
        .bind(keys.iter().map(|k| k.kid).collect::<Vec<_>>())
        .bind(keys.iter().map(|k| k.organization_id).collect::<Vec<_>>())
        .bind(keys.iter().map(|k| k.original_event_id.clone()).collect::<Vec<_>>())
        .execute(&mut **connection)
        .await
        .map(|done| done.rows_affected())
}

/// Column INSERT without `seq`/`txid`; rows keep the batch order for IDENTITY.
/// Allocates the same xid8 used by journal.event's DEFAULT in this transaction.
/// Existing pg_catalog EXECUTE privileges suffice; event needs no SELECT grant.
pub(crate) async fn current_txid(connection: &mut Connection) -> Result<u64, Error> {
    let row = sqlx::query("SELECT pg_catalog.pg_current_xact_id()::text")
        .fetch_one(&mut **connection)
        .await?;
    row.try_get::<&str, _>(0)?
        .parse()
        .map_err(|_| Error::Protocol("current_txid_invalid".into()))
}

pub(crate) async fn insert_records(
    connection: &mut Connection,
    received_at: DateTime<Utc>,
    records: &[RecordInsert],
) -> Result<u64, Error> {
    let column = |f: fn(&RecordInsert) -> i16| records.iter().map(f).collect::<Vec<_>>();
    let flag = |f: fn(&RecordInsert) -> bool| records.iter().map(f).collect::<Vec<_>>();
    // Plan validation bounds payload + 120 to i32; saturate defensively.
    let bytes: Vec<i32> = records
        .iter()
        .map(|r| i32::try_from(r.payload.len() + 120).unwrap_or(i32::MAX))
        .collect();
    sqlx::query("INSERT INTO journal.event (accepted_at, organization_id, project_id, environment_id, env_kind, source_class, bill_class, event_id, generation, analytic_date, tariff_rules_version, schema_version, cleaner_version, payload_format, batch_index, record_bytes, late, clock_skew, has_business_key, payload) SELECT $1::timestamptz, r.organization_id, r.project_id, r.environment_id, r.env_kind, r.source_class, r.bill_class, r.event_id, r.generation, r.analytic_date, r.tariff_rules_version, r.schema_version, r.cleaner_version, r.payload_format, r.batch_index, r.record_bytes, r.late, r.clock_skew, r.has_business_key, r.payload FROM unnest($2::uuid[], $3::uuid[], $4::uuid[], $5::smallint[], $6::smallint[], $7::smallint[], $8::text[], $9::bigint[], $10::date[], $11::integer[], $12::smallint[], $13::smallint[], $14::smallint[], $15::smallint[], $16::integer[], $17::boolean[], $18::boolean[], $19::boolean[], $20::bytea[]) WITH ORDINALITY AS r(organization_id, project_id, environment_id, env_kind, source_class, bill_class, event_id, generation, analytic_date, tariff_rules_version, schema_version, cleaner_version, payload_format, batch_index, record_bytes, late, clock_skew, has_business_key, payload, ordinal) ORDER BY r.ordinal")
        .bind(received_at)
        .bind(records.iter().map(|r| r.organization_id).collect::<Vec<_>>())
        .bind(records.iter().map(|r| r.project_id).collect::<Vec<_>>())
        .bind(records.iter().map(|r| r.environment_id).collect::<Vec<_>>())
        .bind(column(|r| r.env_kind))
        .bind(column(|r| r.source_class))
        .bind(column(|r| r.bill_class))
        .bind(records.iter().map(|r| r.event_id.clone()).collect::<Vec<_>>())
        .bind(records.iter().map(|r| r.generation).collect::<Vec<_>>())
        .bind(records.iter().map(|r| r.analytic_date).collect::<Vec<_>>())
        .bind(records.iter().map(|r| r.tariff_rules_version).collect::<Vec<_>>())
        .bind(column(|r| r.schema_version))
        .bind(column(|r| r.cleaner_version))
        .bind(column(|r| r.payload_format.code()))
        .bind(column(|r| r.batch_index))
        .bind(bytes)
        .bind(flag(|r| r.late))
        .bind(flag(|r| r.clock_skew))
        .bind(flag(|r| r.has_business_key))
        .bind(records.iter().map(|r| r.payload.clone()).collect::<Vec<_>>())
        .execute(&mut **connection)
        .await
        .map(|done| done.rows_affected())
}

pub(crate) async fn commit(connection: &mut Connection) -> Result<(), Error> {
    sqlx::query("COMMIT").execute(&mut **connection).await?;
    Ok(())
}

pub(crate) async fn rollback(connection: &mut Connection) -> Result<(), Error> {
    sqlx::query("ROLLBACK").execute(&mut **connection).await?;
    Ok(())
}

/// `L := pg_current_wal_flush_lsn()` after COMMIT (with or without inserts).
pub(crate) async fn flush_lsn(connection: &mut Connection) -> Result<Option<u64>, Error> {
    let row = sqlx::query("SELECT pg_catalog.pg_current_wal_flush_lsn()::text")
        .fetch_one(&mut **connection)
        .await?;
    Ok(row
        .try_get::<Option<String>, _>(0)?
        .as_deref()
        .and_then(parse_lsn))
}

/// `journal.standby_flush_lsn()`; `None` when no synchronous standby streams.
pub(crate) async fn standby_flush_lsn(connection: &mut Connection) -> Result<Option<u64>, Error> {
    let row = sqlx::query("SELECT journal.standby_flush_lsn()::text")
        .fetch_one(&mut **connection)
        .await?;
    Ok(row
        .try_get::<Option<String>, _>(0)?
        .as_deref()
        .and_then(parse_lsn))
}

/// One `budget_snapshot` row, as read by `ingest_writer` (2-01 S6 reader).
/// `values`: unprocessed, organization unprocessed, side pool, organization
/// side, key, organization key, free, n_live, horizon lag; `server_age_ms`:
/// `clock_timestamp() − written_at`. A quota row (2-03) also carries its
/// dimensions, `window_count`, the `window_start` it was summed over (2-38)
/// and whether it was written by the same cycle as the global row.
#[derive(Clone, Debug)]
pub(crate) struct BudgetRow {
    pub scope: String,
    pub organization_id: Option<Uuid>,
    pub values: [i64; 9],
    pub mode: String,
    pub server_age_ms: i64,
    pub quota: Option<QuotaRow>,
    pub counted: Option<super::CountedBoundary>,
    pub quota_epoch_ready: bool,
    pub written_at: DateTime<Utc>,
}

/// The quota part of a `scope = 'quota'` row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct QuotaRow {
    pub env_kind: i16,
    pub source_class: i16,
    pub bill_class: i16,
    pub window_count: i64,
    /// Start of the window this count was summed over (2-38).
    pub window_start: DateTime<Utc>,
    /// `written_at` equals the global row's: published by the current cycle.
    pub current: bool,
}

pub(crate) async fn budget_rows(pool: &PgPool) -> Result<Vec<BudgetRow>, Error> {
    let rows = sqlx::query("SELECT b.scope, b.organization_id, b.unprocessed_bytes, b.organization_unprocessed_bytes, b.side_pool_bytes, b.organization_side_bytes, b.key_bytes, b.organization_key_bytes, b.free_bytes, b.mode, b.n_live, b.horizon_lag_ms, (EXTRACT(EPOCH FROM pg_catalog.clock_timestamp() - b.written_at) * 1000)::bigint, b.env_kind, b.source_class, b.bill_class, b.window_count, b.window_start, b.written_at = (SELECT g.written_at FROM journal.budget_snapshot g WHERE g.scope = 'global'), CASE WHEN b.counted_epoch = m.epoch THEN b.counted_epoch END, CASE WHEN b.counted_epoch = m.epoch THEN b.counted_txid::text END, COALESCE(m.phase = 'active' AND ((m.operation_id IS NULL AND m.generation = 1 AND b.seeded_epoch IS NULL AND b.seed_op_id IS NULL AND b.seed_phase IS NULL AND b.seed_target_dataset_id IS NULL AND b.seed_target_activation_id IS NULL AND b.seed_target_epoch IS NULL AND b.seed_old_source_sha256 IS NULL AND b.seed_input_sha256 IS NULL AND b.seed_cut_dataset_id IS NULL AND b.seed_cut_activation_id IS NULL AND b.seed_cut_epoch IS NULL AND b.seed_cut_txid IS NULL AND b.seed_cut_seq IS NULL AND b.ledger_final_receipt_id IS NULL) OR (b.seed_phase = 'verified' AND b.seeded_epoch = m.epoch AND b.seed_target_epoch = m.epoch AND b.seed_target_dataset_id = m.dataset_id AND b.seed_target_activation_id = m.activation_id AND b.seed_cut_epoch = m.epoch AND b.seed_cut_dataset_id = m.dataset_id AND b.seed_cut_activation_id = m.activation_id)), false), b.written_at FROM journal.budget_snapshot b LEFT JOIN journal.journal_meta m ON true WHERE b.scope IN ('global', 'organization', 'quota') AND (b.scope <> 'quota' OR b.written_at = (SELECT g.written_at FROM journal.budget_snapshot g WHERE g.scope = 'global'))")
        .fetch_all(pool)
        .await?;
    rows.iter()
        .map(|row| {
            let mut values = [0_i64; 9];
            for (slot, index) in values.iter_mut().zip([2, 3, 4, 5, 6, 7, 8, 10, 11]) {
                *slot = row.try_get(index)?;
            }
            Ok(BudgetRow {
                scope: row.try_get(0)?,
                organization_id: row.try_get(1)?,
                values,
                mode: row.try_get(9)?,
                server_age_ms: row.try_get(12)?,
                counted: counted_boundary(row.try_get(19)?, row.try_get::<Option<&str>, _>(20)?)
                    .map_err(|reason| Error::Protocol(reason.into()))?,
                quota_epoch_ready: row.try_get(21)?,
                written_at: row.try_get(22)?,
                quota: quota_row(
                    (
                        row.try_get(13)?,
                        row.try_get(14)?,
                        row.try_get(15)?,
                        row.try_get(16)?,
                        row.try_get(17)?,
                    ),
                    row.try_get(18)?,
                ),
            })
        })
        .collect()
}

/// All NULL is unknown; epoch plus NULL txid is confirmed bottom.
fn counted_boundary(
    epoch: Option<i32>,
    txid: Option<&str>,
) -> Result<Option<super::CountedBoundary>, &'static str> {
    let Some(epoch) = epoch else {
        return if txid.is_none() {
            Ok(None)
        } else {
            Err("counted_origin_missing")
        };
    };
    if !(1..=8_388_607).contains(&epoch) {
        return Err("counted_out_of_range");
    }
    let txid = txid
        .map(str::parse::<u64>)
        .transpose()
        .map_err(|_| "counted_txid_invalid")?;
    Ok(Some(super::CountedBoundary { epoch, txid }))
}

/// The quota columns of one row: `env_kind`, `source_class`, `bill_class`,
/// `window_count`, `window_start`.
type QuotaColumns = (
    Option<i16>,
    Option<i16>,
    Option<i16>,
    Option<i64>,
    Option<DateTime<Utc>>,
);

/// Dimensions and the window are all present or all absent (DDL CHECKs); a
/// partial set is left to [`super::budget::assemble`], which rejects it with
/// the scope rather than guessing a window for a count.
fn quota_row(dimensions: QuotaColumns, current: Option<bool>) -> Option<QuotaRow> {
    let (
        Some(env_kind),
        Some(source_class),
        Some(bill_class),
        Some(window_count),
        Some(window_start),
    ) = dimensions
    else {
        return None;
    };
    Some(QuotaRow {
        env_kind,
        source_class,
        bill_class,
        window_count,
        window_start,
        current: current.unwrap_or(false),
    })
}

/// `X/Y` hexadecimal pg_lsn text to its 64-bit position.
pub(crate) fn parse_lsn(text: &str) -> Option<u64> {
    let (high, low) = text.split_once('/')?;
    let high = u32::from_str_radix(high, 16).ok()?;
    let low = u32::from_str_radix(low, 16).ok()?;
    Some((u64::from(high) << 32) | u64::from(low))
}

pub(crate) async fn load_origin(pool: &PgPool) -> Result<super::types::JournalOrigin, Error> {
    active_origin(pool).await?.ok_or(Error::RowNotFound)
}

/// The active `journal_meta` row, `None` without one.
#[rustfmt::skip]
pub(crate) async fn active_origin(pool: &PgPool) -> Result<Option<super::types::JournalOrigin>, Error> {
    let row = sqlx::query("SELECT dataset_id, activation_id, epoch FROM journal.journal_meta WHERE phase = 'active'")
    .fetch_optional(pool)
    .await?;
    row.map(|row| {
        Ok(super::types::JournalOrigin {
            dataset_id: row.try_get(0)?,
            activation_id: row.try_get(1)?,
            epoch: row.try_get(2)?,
        })
    })
    .transpose()
}

#[cfg(test)]
mod tests {
    use super::{counted_boundary, parse_lsn};

    #[test]
    fn counted_boundary_distinguishes_unknown_bottom_and_invalid_columns() {
        assert_eq!(counted_boundary(None, None), Ok(None));
        assert_eq!(counted_boundary(Some(1), None).unwrap().unwrap().txid, None);
        assert_eq!(
            counted_boundary(Some(1), Some("18446744073709551615"))
                .unwrap()
                .unwrap()
                .txid,
            Some(u64::MAX)
        );
        for (epoch, txid) in [
            (None, Some("4")),
            (Some(0), None),
            (Some(8_388_608), None),
            (Some(1), Some("x")),
            (Some(1), Some("18446744073709551616")),
        ] {
            assert!(counted_boundary(epoch, txid).is_err());
        }
    }

    #[test]
    fn lsn_text_parses_as_a_64_bit_position() {
        assert_eq!(parse_lsn("0/3000060"), Some(0x0300_0060));
        assert_eq!(parse_lsn("1/0"), Some(1 << 32));
        assert_eq!(parse_lsn("FFFFFFFF/FFFFFFFF"), Some(u64::MAX));
        assert!(parse_lsn("1/0") > parse_lsn("0/FFFFFFFF"));
        for invalid in ["", "0", "x/1", "0/100000000"] {
            assert_eq!(parse_lsn(invalid), None, "{invalid}");
        }
    }
}

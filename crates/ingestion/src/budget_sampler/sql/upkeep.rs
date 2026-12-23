//! Statements outside the cycle: the ⊥ cursor, the start-up recount (D4),
//! key accounting (D3), the volume estimate and the size audit (D5).
use crate::budget_sampler::recount::LaneBytes;
use crate::budget_sampler::types::{Cursor, Position, position_binds};
use chrono::{DateTime, Utc};
use sqlx::Error;
use sqlx::PgConnection;
use sqlx::Row as _;
use uuid::Uuid;

/// ⊥ `sampler_cursor` with the origin of `journal_meta`, only for an active
/// generation 1 without an operation and without a row (D1). True if inserted.
/// Genesis writes no seed field: its marker is the absence of all of them
/// (the 2-01 hourly projection reads any seed field as a folded source).
pub(crate) async fn init_cursor(connection: &mut PgConnection) -> Result<bool, Error> {
    let done = sqlx::query("INSERT INTO journal.sampler_cursor (dataset_id, activation_id, epoch, txid, seq) SELECT m.dataset_id, m.activation_id, m.epoch, NULL, NULL FROM journal.journal_meta m WHERE m.generation = 1 AND m.phase = 'active' AND m.operation_id IS NULL AND NOT EXISTS (SELECT FROM journal.sampler_cursor c) ON CONFLICT DO NOTHING")
        .execute(&mut *connection)
        .await?;
    Ok(done.rows_affected() == 1)
}

/// Session-level 10 min bounds of the recount session, set before BEGIN
/// (ADR-0001 §7, К-5: SET LOCAL could not extend an armed timer).
pub(crate) async fn recount_timeouts(connection: &mut PgConnection) -> Result<(), Error> {
    sqlx::query("SELECT pg_catalog.set_config('statement_timeout', '10min', false), pg_catalog.set_config('transaction_timeout', '10min', false)")
        .execute(&mut *connection)
        .await?;
    Ok(())
}

/// Proof that the recount `set_config` landed: the value is `10min` and the
/// source is this session, not the return value of `set_config` (that always
/// echoes the argument) and not `current_setting` alone.
pub(crate) async fn recount_timeout_proof(
    connection: &mut PgConnection,
) -> Result<(String, String, String, String), Error> {
    let row = sqlx::query("SELECT pg_catalog.current_setting('statement_timeout'), (SELECT s.source FROM pg_catalog.pg_settings AS s WHERE s.name = 'statement_timeout'), pg_catalog.current_setting('transaction_timeout'), (SELECT t.source FROM pg_catalog.pg_settings AS t WHERE t.name = 'transaction_timeout')")
        .fetch_one(&mut *connection)
        .await?;
    Ok((
        row.try_get(0)?,
        row.try_get(1)?,
        row.try_get(2)?,
        row.try_get(3)?,
    ))
}

/// `journal_cursor` J (five granted columns) and `sampler_cursor` Sc.
#[derive(Debug)]
pub(crate) struct Cursors {
    pub journal: Result<Option<Cursor>, &'static str>,
    pub sampler: Result<Option<Cursor>, &'static str>,
}

pub(crate) async fn cursors(connection: &mut PgConnection) -> Result<Cursors, Error> {
    let row = sqlx::query("SELECT j.dataset_id, j.activation_id, j.epoch, j.txid::text, j.seq, c.dataset_id, c.activation_id, c.epoch, c.txid::text, c.seq FROM (SELECT 1) AS one LEFT JOIN journal.journal_cursor j ON true LEFT JOIN journal.sampler_cursor c ON true")
        .fetch_one(&mut *connection)
        .await?;
    let journal = super::origin_from(row.try_get(0)?, row.try_get(1)?, row.try_get(2)?);
    let journal_position = Position::from_columns(
        row.try_get::<Option<String>, _>(3)?.as_deref(),
        row.try_get(4)?,
    );
    let sampler = super::origin_from(row.try_get(5)?, row.try_get(6)?, row.try_get(7)?);
    let sampler_position = Position::from_columns(
        row.try_get::<Option<String>, _>(8)?.as_deref(),
        row.try_get(9)?,
    );
    let cursor = |origin: Option<_>, position: Result<Option<Position>, &'static str>| match origin
    {
        None => Ok(None),
        Some(origin) => position.map(|position| Some(Cursor { origin, position })),
    };
    Ok(Cursors {
        journal: cursor(journal, journal_position),
        sampler: cursor(sampler, sampler_position),
    })
}

pub(crate) async fn processed(connection: &mut PgConnection) -> Result<Vec<LaneBytes>, Error> {
    let rows =
        sqlx::query("SELECT p.organization_id, p.lane, p.bytes FROM journal.org_processed_bytes p")
            .fetch_all(&mut *connection)
            .await?;
    rows.iter()
        .map(|row| {
            Ok(LaneBytes {
                organization_id: row.try_get(0)?,
                lane_code: row.try_get(1)?,
                bytes: row.try_get(2)?,
            })
        })
        .collect()
}

/// Σ `record_bytes` per (organization, lane) of `(lower, upper]`; a ⊥ lower
/// bound has no lower predicate (R3).
pub(crate) async fn interval_sums(
    connection: &mut PgConnection,
    lower: Option<Position>,
    upper: Position,
) -> Result<Vec<LaneBytes>, Error> {
    let rows = match lower {
        None => sqlx::query("SELECT l.organization_id, l.lane, pg_catalog.sum(l.record_bytes)::bigint FROM (SELECT organization_id, record_bytes, CASE WHEN env_kind = 1 AND bill_class <> 3 THEN 1::smallint ELSE 2::smallint END AS lane FROM journal.event WHERE (txid, seq) <= ($1::xid8, $2::bigint)) AS l GROUP BY l.organization_id, l.lane")
            .bind(upper.txid_text())
            .bind(upper.seq)
            .fetch_all(&mut *connection)
            .await?,
        Some(lower) => sqlx::query("SELECT l.organization_id, l.lane, pg_catalog.sum(l.record_bytes)::bigint FROM (SELECT organization_id, record_bytes, CASE WHEN env_kind = 1 AND bill_class <> 3 THEN 1::smallint ELSE 2::smallint END AS lane FROM journal.event WHERE (txid, seq) > ($1::xid8, $2::bigint) AND (txid, seq) <= ($3::xid8, $4::bigint)) AS l GROUP BY l.organization_id, l.lane")
            .bind(lower.txid_text())
            .bind(lower.seq)
            .bind(upper.txid_text())
            .bind(upper.seq)
            .fetch_all(&mut *connection)
            .await?,
    };
    rows.iter()
        .map(|row| {
            Ok(LaneBytes {
                organization_id: row.try_get(0)?,
                lane_code: row.try_get(1)?,
                bytes: row.try_get(2)?,
            })
        })
        .collect()
}

/// CAS before the recount write: `sampler_cursor` and `journal_cursor` are
/// still the ones of snapshot S (NULL-safe); locks the sampler row.
pub(crate) async fn recount_cas(
    connection: &mut PgConnection,
    sampler: Cursor,
    journal: Cursor,
) -> Result<bool, Error> {
    let (sampler_txid, sampler_seq) = position_binds(sampler.position);
    let (journal_txid, journal_seq) = position_binds(journal.position);
    let done = sqlx::query("UPDATE journal.sampler_cursor AS c SET seq = c.seq WHERE c.dataset_id IS NOT DISTINCT FROM $1::uuid AND c.activation_id IS NOT DISTINCT FROM $2::uuid AND c.epoch IS NOT DISTINCT FROM $3::integer AND c.txid IS NOT DISTINCT FROM $4::xid8 AND c.seq IS NOT DISTINCT FROM $5::bigint AND EXISTS (SELECT FROM journal.journal_cursor j WHERE j.dataset_id IS NOT DISTINCT FROM $6::uuid AND j.activation_id IS NOT DISTINCT FROM $7::uuid AND j.epoch IS NOT DISTINCT FROM $8::integer AND j.txid IS NOT DISTINCT FROM $9::xid8 AND j.seq IS NOT DISTINCT FROM $10::bigint)")
        .bind(sampler.origin.dataset_id)
        .bind(sampler.origin.activation_id)
        .bind(sampler.origin.epoch)
        .bind(sampler_txid)
        .bind(sampler_seq)
        .bind(journal.origin.dataset_id)
        .bind(journal.origin.activation_id)
        .bind(journal.origin.epoch)
        .bind(journal_txid)
        .bind(journal_seq)
        .execute(&mut *connection)
        .await?;
    Ok(done.rows_affected() == 1)
}

/// Overwrites `org_accepted_bytes` with the recount; rows outside it become 0.
pub(crate) async fn write_recount(
    connection: &mut PgConnection,
    rows: &[LaneBytes],
) -> Result<(), Error> {
    let organizations: Vec<Uuid> = rows.iter().map(|row| row.organization_id).collect();
    let lanes: Vec<i16> = rows.iter().map(|row| row.lane_code).collect();
    let bytes: Vec<i64> = rows.iter().map(|row| row.bytes).collect();
    sqlx::query("INSERT INTO journal.org_accepted_bytes AS a (organization_id, lane, bytes) SELECT r.organization_id, r.lane, r.bytes FROM unnest($1::uuid[], $2::smallint[], $3::bigint[]) AS r(organization_id, lane, bytes) ON CONFLICT (organization_id, lane) DO UPDATE SET bytes = EXCLUDED.bytes")
        .bind(organizations.clone())
        .bind(lanes.clone())
        .bind(bytes)
        .execute(&mut *connection)
        .await?;
    sqlx::query("UPDATE journal.org_accepted_bytes AS a SET bytes = 0 WHERE a.bytes <> 0 AND NOT EXISTS (SELECT FROM unnest($1::uuid[], $2::smallint[]) AS r(organization_id, lane) WHERE r.organization_id = a.organization_id AND r.lane = a.lane)")
        .bind(organizations)
        .bind(lanes)
        .execute(&mut *connection)
        .await?;
    Ok(())
}

/// Every key leaf: (kind, hour bound or NULL, `pg_total_relation_size`).
pub(crate) async fn key_leaves(
    connection: &mut PgConnection,
) -> Result<Vec<(i16, Option<DateTime<Utc>>, i64)>, Error> {
    let rows =
        sqlx::query("SELECT s.kind, s.hour_utc, s.total_bytes FROM journal.key_stats() AS s")
            .fetch_all(&mut *connection)
            .await?;
    rows.iter()
        .map(|row| Ok((row.try_get(0)?, row.try_get(1)?, row.try_get(2)?)))
        .collect()
}

/// Counts of `[from, to)` replace `key_usage` rows of that interval; rows of
/// the interval without a count are deleted. Returns (upserted, deleted).
pub(crate) async fn count_keys(
    connection: &mut PgConnection,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<(i64, i64), Error> {
    let row = sqlx::query("WITH counted AS MATERIALIZED (SELECT s.kind, s.hour_utc, s.organization_id, s.keys FROM journal.key_stats($1::timestamptz, $2::timestamptz) AS s WHERE s.keys IS NOT NULL), upserted AS (INSERT INTO journal.key_usage AS k (organization_id, hour, kind, keys) SELECT c.organization_id, c.hour_utc, c.kind, c.keys FROM counted c ON CONFLICT (organization_id, hour, kind) DO UPDATE SET keys = EXCLUDED.keys RETURNING 1), removed AS (DELETE FROM journal.key_usage AS k WHERE k.hour >= $1::timestamptz AND k.hour < $2::timestamptz AND NOT EXISTS (SELECT FROM counted c WHERE c.organization_id = k.organization_id AND c.hour_utc = k.hour AND c.kind = k.kind) RETURNING 1) SELECT (SELECT pg_catalog.count(*) FROM upserted), (SELECT pg_catalog.count(*) FROM removed)")
        .bind(from)
        .bind(to)
        .fetch_one(&mut *connection)
        .await?;
    Ok((row.try_get(0)?, row.try_get(1)?))
}

/// Rows of a (kind, hour) without a leaf (dropped partition) and rows older
/// than 7 days (К-37 safety net).
pub(crate) async fn prune_keys(connection: &mut PgConnection) -> Result<u64, Error> {
    let done = sqlx::query("WITH leaves AS MATERIALIZED (SELECT s.kind, s.hour_utc FROM journal.key_stats() AS s) DELETE FROM journal.key_usage AS k WHERE k.hour < pg_catalog.clock_timestamp() - interval '7 days' OR NOT EXISTS (SELECT FROM leaves l WHERE l.kind = k.kind AND l.hour_utc = k.hour)")
        .execute(&mut *connection)
        .await?;
    Ok(done.rows_affected())
}

/// Σ `key_usage.keys` (the logical side of the key audit).
// Kept unformatted: the source boundary check needs the literal inside the call.
#[rustfmt::skip]
pub(crate) async fn total_keys(connection: &mut PgConnection) -> Result<i64, Error> {
    let row = sqlx::query("SELECT COALESCE(pg_catalog.sum(k.keys), 0)::bigint FROM journal.key_usage AS k")
        .fetch_one(&mut *connection)
        .await?;
    row.try_get(0)
}

pub(crate) async fn db_size(connection: &mut PgConnection) -> Result<(i64, i64), Error> {
    let row = sqlx::query("SELECT d.database_bytes, d.wal_bytes FROM journal.db_size() AS d")
        .fetch_one(&mut *connection)
        .await?;
    Ok((row.try_get(0)?, row.try_get(1)?))
}

/// Range leaves of `journal.event`: (lower, upper, `pg_total_relation_size`),
/// from the catalog (pg_partition_tree), never from names.
pub(crate) async fn journal_leaves(
    connection: &mut PgConnection,
) -> Result<Vec<(DateTime<Utc>, DateTime<Utc>, i64)>, Error> {
    let rows = sqlx::query("SELECT pg_catalog.split_part(l.bound, '''', 2)::timestamptz, pg_catalog.split_part(l.bound, '''', 4)::timestamptz, pg_catalog.pg_total_relation_size(l.relid) FROM (SELECT t.relid, pg_catalog.pg_get_expr(c.relpartbound, c.oid) AS bound FROM pg_catalog.pg_partition_tree('journal.event'::regclass) AS t JOIN pg_catalog.pg_class AS c ON c.oid = t.relid WHERE t.isleaf) AS l WHERE l.bound LIKE 'FOR VALUES FROM (''%'') TO (''%'')' ORDER BY 1")
        .fetch_all(&mut *connection)
        .await?;
    rows.iter()
        .map(|row| Ok((row.try_get(0)?, row.try_get(1)?, row.try_get(2)?)))
        .collect()
}

/// True when the hour leaf is still in the catalog. A dropped partition must
/// not be summed as zero.
pub(crate) async fn journal_leaf_present(
    connection: &mut PgConnection,
    lower: DateTime<Utc>,
    upper: DateTime<Utc>,
) -> Result<bool, Error> {
    let row = sqlx::query("SELECT EXISTS (SELECT FROM (SELECT pg_catalog.pg_get_expr(c.relpartbound, c.oid) AS bound FROM pg_catalog.pg_partition_tree('journal.event'::regclass) AS t JOIN pg_catalog.pg_class AS c ON c.oid = t.relid WHERE t.isleaf) AS l WHERE pg_catalog.split_part(l.bound, '''', 2)::timestamptz = $1::timestamptz AND pg_catalog.split_part(l.bound, '''', 4)::timestamptz = $2::timestamptz)")
        .bind(lower)
        .bind(upper)
        .fetch_one(&mut *connection)
        .await?;
    row.try_get(0)
}

/// Σ `record_bytes` of one hour leaf (partition pruning on `accepted_at`).
pub(crate) async fn journal_leaf_bytes(
    connection: &mut PgConnection,
    lower: DateTime<Utc>,
    upper: DateTime<Utc>,
) -> Result<i64, Error> {
    let row = sqlx::query("SELECT COALESCE(pg_catalog.sum(e.record_bytes), 0)::bigint FROM journal.event AS e WHERE e.accepted_at >= $1::timestamptz AND e.accepted_at < $2::timestamptz")
        .bind(lower)
        .bind(upper)
        .fetch_one(&mut *connection)
        .await?;
    row.try_get(0)
}

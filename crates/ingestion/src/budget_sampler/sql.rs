//! Every statement of the sampler cycle and the leader session: literal SQL,
//! bind-only values. The exact texts (with those of [`upkeep`]) are
//! registered in `scripts/ci/journal_policy.json` (`sampler_queries`) and
//! checked by `scripts/ci/cp_source_checks.py`. Journal rows are read through
//! the granted accounting columns only; `xid8` travels as decimal text.
//! Session settings of the role (ADR-0001 §7): `statement_timeout` 10 s,
//! `transaction_timeout` 30 s, `idle_in_transaction_session_timeout` 5 s,
//! `lock_timeout` 1 s, the `log_*` set of the role, `synchronous_commit = local`.
//! The session also pins `TimeZone = UTC` and `DateStyle = ISO, MDY` so leaf
//! bounds parse the same way `journal.key_stats` does.
pub(crate) mod upkeep;

use super::types::{Cursor, Meta, Origin, Position, position_binds};
use chrono::{DateTime, Utc};
use sqlx::Error;
use sqlx::PgConnection;
use sqlx::Row as _;
use uuid::Uuid;

/// Settings the leader session must show (ADR-0001 §7, §12).
#[derive(Debug)]
pub(crate) struct SessionView {
    pub user: String,
    pub synchronous_commit: String,
    pub statement_timeout: String,
    pub transaction_timeout: String,
    pub idle_in_transaction_session_timeout: String,
    pub lock_timeout: String,
    pub log_parameter_max_length: String,
    pub log_parameter_max_length_on_error: String,
    pub log_error_verbosity: String,
    pub log_statement: String,
    pub log_min_duration_statement: String,
    pub time_zone: String,
    pub date_style: String,
    pub row_security: String,
}

/// Pins the calendar before any leaf-bound parse on this session.
pub(crate) async fn pin_calendar(connection: &mut PgConnection) -> Result<(), Error> {
    sqlx::query("SELECT pg_catalog.set_config('TimeZone', 'UTC', false), pg_catalog.set_config('DateStyle', 'ISO, MDY', false)")
        .execute(&mut *connection)
        .await?;
    Ok(())
}

/// The session contract (actual LOGIN, ADR-0001 §7, §12).
pub(crate) async fn session(connection: &mut PgConnection) -> Result<SessionView, Error> {
    let row = sqlx::query("SELECT session_user::text, pg_catalog.current_setting('synchronous_commit'), pg_catalog.current_setting('statement_timeout'), pg_catalog.current_setting('transaction_timeout'), pg_catalog.current_setting('idle_in_transaction_session_timeout'), pg_catalog.current_setting('lock_timeout'), pg_catalog.current_setting('log_parameter_max_length'), pg_catalog.current_setting('log_parameter_max_length_on_error'), pg_catalog.current_setting('log_error_verbosity'), pg_catalog.current_setting('log_statement'), pg_catalog.current_setting('log_min_duration_statement'), pg_catalog.current_setting('TimeZone'), pg_catalog.current_setting('DateStyle'), pg_catalog.current_setting('row_security')")
        .fetch_one(&mut *connection)
        .await?;
    Ok(SessionView {
        user: row.try_get(0)?,
        synchronous_commit: row.try_get(1)?,
        statement_timeout: row.try_get(2)?,
        transaction_timeout: row.try_get(3)?,
        idle_in_transaction_session_timeout: row.try_get(4)?,
        lock_timeout: row.try_get(5)?,
        log_parameter_max_length: row.try_get(6)?,
        log_parameter_max_length_on_error: row.try_get(7)?,
        log_error_verbosity: row.try_get(8)?,
        log_statement: row.try_get(9)?,
        log_min_duration_statement: row.try_get(10)?,
        time_zone: row.try_get(11)?,
        date_style: row.try_get(12)?,
        row_security: row.try_get(13)?,
    })
}

/// Session advisory lock of the sampler leader (classid 10601, objid 5),
/// taken through `journal.sampler_leader_try()` (idempotent).
pub(crate) async fn try_lock(connection: &mut PgConnection) -> Result<bool, Error> {
    let row = sqlx::query("SELECT journal.sampler_leader_try()")
        .fetch_one(&mut *connection)
        .await?;
    row.try_get(0)
}

/// Own `ingest_heartbeat` row (every instance, every cycle).
pub(crate) async fn heartbeat(
    connection: &mut PgConnection,
    instance_id: &str,
) -> Result<(), Error> {
    sqlx::query("INSERT INTO journal.ingest_heartbeat AS h (instance_id, seen_at) VALUES ($1, pg_catalog.clock_timestamp()) ON CONFLICT (instance_id) DO UPDATE SET seen_at = EXCLUDED.seen_at")
        .bind(instance_id)
        .execute(&mut *connection)
        .await?;
    Ok(())
}

/// К-37: rows of instances silent for more than 24 h.
pub(crate) async fn heartbeat_retention(connection: &mut PgConnection) -> Result<u64, Error> {
    let done = sqlx::query("DELETE FROM journal.ingest_heartbeat AS h WHERE h.seen_at < pg_catalog.clock_timestamp() - interval '24 hours'")
        .execute(&mut *connection)
        .await?;
    Ok(done.rows_affected())
}

/// `T_k`, taken before the cycle snapshot.
pub(crate) async fn clock(connection: &mut PgConnection) -> Result<DateTime<Utc>, Error> {
    let row = sqlx::query("SELECT pg_catalog.clock_timestamp()")
        .fetch_one(&mut *connection)
        .await?;
    row.try_get(0)
}

pub(crate) async fn begin_read(connection: &mut PgConnection) -> Result<(), Error> {
    sqlx::query("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *connection)
        .await?;
    Ok(())
}

pub(crate) async fn begin_write(connection: &mut PgConnection) -> Result<(), Error> {
    sqlx::query("BEGIN ISOLATION LEVEL READ COMMITTED, READ WRITE")
        .execute(&mut *connection)
        .await?;
    Ok(())
}

pub(crate) async fn commit(connection: &mut PgConnection) -> Result<(), Error> {
    sqlx::query("COMMIT").execute(&mut *connection).await?;
    Ok(())
}

pub(crate) async fn rollback(connection: &mut PgConnection) -> Result<(), Error> {
    sqlx::query("ROLLBACK").execute(&mut *connection).await?;
    Ok(())
}

/// First statement of the cycle snapshot: horizon, state and volume inputs.
#[derive(Debug)]
pub(crate) struct State {
    pub horizon: Option<String>,
    pub xmax: Option<String>,
    pub meta: Option<Meta>,
    pub cursor: Result<Option<Cursor>, &'static str>,
    pub seed: super::types::SeedState,
    pub guard: Option<(i64, i64)>,
    pub mode: Option<String>,
}

pub(crate) async fn state(connection: &mut PgConnection) -> Result<State, Error> {
    let row = sqlx::query("SELECT pg_catalog.pg_snapshot_xmin(pg_catalog.pg_current_snapshot())::text, pg_catalog.pg_snapshot_xmax(pg_catalog.pg_current_snapshot())::text, m.dataset_id, m.activation_id, m.epoch, m.generation, m.phase = 'active', m.operation_id IS NOT NULL, c.dataset_id, c.activation_id, c.epoch, c.txid::text, c.seq, EXISTS (SELECT FROM journal.budget_snapshot b WHERE b.seed_op_id IS NOT NULL), g.free_bytes, (EXTRACT(EPOCH FROM pg_catalog.clock_timestamp() - g.at) * 1000)::bigint, l.mode FROM (SELECT 1) AS one LEFT JOIN journal.journal_meta m ON true LEFT JOIN journal.sampler_cursor c ON true LEFT JOIN journal.guard_disk g ON true LEFT JOIN LATERAL (SELECT d.mode FROM journal.durability_log d ORDER BY d.at DESC LIMIT 1) AS l ON true")
        .fetch_one(&mut *connection)
        .await?;
    let meta = meta_from(
        origin_from(row.try_get(2)?, row.try_get(3)?, row.try_get(4)?),
        row.try_get(5)?,
        row.try_get(6)?,
        row.try_get(7)?,
    );
    let cursor_origin = origin_from(row.try_get(8)?, row.try_get(9)?, row.try_get(10)?);
    let cursor = match cursor_origin {
        None => Ok(None),
        Some(origin) => Position::from_columns(
            row.try_get::<Option<String>, _>(11)?.as_deref(),
            row.try_get(12)?,
        )
        .map(|position| Some(Cursor { origin, position })),
    };
    let free: Option<i64> = row.try_get(14)?;
    let age: Option<i64> = row.try_get(15)?;
    Ok(State {
        horizon: row.try_get(0)?,
        xmax: row.try_get(1)?,
        meta,
        cursor,
        seed: super::seed_state::read(connection).await?,
        guard: free.zip(age),
        mode: row.try_get(16)?,
    })
}

/// Read range of the cycle and the oldest unread row (see `horizon.rs`).
#[derive(Debug)]
pub(crate) struct Bounds {
    pub rows: i64,
    pub record_bytes: i64,
    pub last_txid: Option<String>,
    pub last_seq: Option<i64>,
    pub oldest_unread: Option<DateTime<Utc>>,
    /// Rows below the horizon stayed unread because of the cycle limits.
    pub truncated: bool,
}

/// Rows after the cursor in `(txid, seq)` order: the cycle reads the prefix
/// with `txid < h`, at most `rows` rows and while the bytes before a row stay
/// below `bytes`; `probe` more rows give the oldest unread `accepted_at` and
/// tell whether readable rows (`txid < h`) were left for the next cycle.
pub(crate) async fn bounds(
    connection: &mut PgConnection,
    horizon: &str,
    cursor: Option<Position>,
    limits: (i64, i64, i64),
) -> Result<Bounds, Error> {
    let (rows, probe, bytes) = limits;
    let row = match cursor {
        None => sqlx::query("WITH ordered AS MATERIALIZED (SELECT e.txid, e.seq, e.accepted_at, e.record_bytes, e.txid < $1::xid8 AS below, pg_catalog.row_number() OVER w AS n, pg_catalog.sum(e.record_bytes) OVER w - e.record_bytes AS before FROM (SELECT o.txid, o.seq, o.accepted_at, o.record_bytes FROM journal.event o ORDER BY o.txid, o.seq LIMIT $2::bigint + $3::bigint) AS e WINDOW w AS (ORDER BY e.txid, e.seq ROWS UNBOUNDED PRECEDING)), batch AS MATERIALIZED (SELECT r.txid, r.seq, r.n, r.record_bytes FROM ordered r WHERE r.below AND r.n <= $2::bigint AND r.before < $4::bigint) SELECT (SELECT pg_catalog.count(*) FROM batch), (SELECT COALESCE(pg_catalog.sum(b.record_bytes), 0)::bigint FROM batch b), (SELECT b.txid::text FROM batch b ORDER BY b.n DESC LIMIT 1), (SELECT b.seq FROM batch b ORDER BY b.n DESC LIMIT 1), (SELECT pg_catalog.min(r.accepted_at) FROM ordered r WHERE NOT (r.below AND r.n <= $2::bigint AND r.before < $4::bigint)), EXISTS (SELECT FROM ordered r WHERE r.below AND NOT (r.n <= $2::bigint AND r.before < $4::bigint))")
            .bind(horizon)
            .bind(rows)
            .bind(probe)
            .bind(bytes)
            .fetch_one(&mut *connection)
            .await?,
        Some(position) => sqlx::query("WITH ordered AS MATERIALIZED (SELECT e.txid, e.seq, e.accepted_at, e.record_bytes, e.txid < $1::xid8 AS below, pg_catalog.row_number() OVER w AS n, pg_catalog.sum(e.record_bytes) OVER w - e.record_bytes AS before FROM (SELECT o.txid, o.seq, o.accepted_at, o.record_bytes FROM journal.event o WHERE (o.txid, o.seq) > ($5::xid8, $6::bigint) ORDER BY o.txid, o.seq LIMIT $2::bigint + $3::bigint) AS e WINDOW w AS (ORDER BY e.txid, e.seq ROWS UNBOUNDED PRECEDING)), batch AS MATERIALIZED (SELECT r.txid, r.seq, r.n, r.record_bytes FROM ordered r WHERE r.below AND r.n <= $2::bigint AND r.before < $4::bigint) SELECT (SELECT pg_catalog.count(*) FROM batch), (SELECT COALESCE(pg_catalog.sum(b.record_bytes), 0)::bigint FROM batch b), (SELECT b.txid::text FROM batch b ORDER BY b.n DESC LIMIT 1), (SELECT b.seq FROM batch b ORDER BY b.n DESC LIMIT 1), (SELECT pg_catalog.min(r.accepted_at) FROM ordered r WHERE NOT (r.below AND r.n <= $2::bigint AND r.before < $4::bigint)), EXISTS (SELECT FROM ordered r WHERE r.below AND NOT (r.n <= $2::bigint AND r.before < $4::bigint))")
            .bind(horizon)
            .bind(rows)
            .bind(probe)
            .bind(bytes)
            .bind(position.txid_text())
            .bind(position.seq)
            .fetch_one(&mut *connection)
            .await?,
    };
    Ok(Bounds {
        rows: row.try_get(0)?,
        record_bytes: row.try_get(1)?,
        last_txid: row.try_get(2)?,
        last_seq: row.try_get(3)?,
        oldest_unread: row.try_get(4)?,
        truncated: row.try_get(5)?,
    })
}

/// Fail-closed check at the start of every write transaction: the leader
/// lock is held by this session in the exclusive mode (a shared lock of the
/// same key is not leadership), plus `journal_meta` and seed state.
#[derive(Debug)]
pub(crate) struct Guard {
    pub lock_held: bool,
    pub meta: Option<Meta>,
    pub seed: super::types::SeedState,
}

pub(crate) async fn guard(connection: &mut PgConnection) -> Result<Guard, Error> {
    let row = sqlx::query("SELECT EXISTS (SELECT FROM pg_catalog.pg_locks l WHERE l.locktype = 'advisory' AND l.classid = 10601 AND l.objid = 5 AND l.objsubid = 2 AND l.mode = 'ExclusiveLock' AND l.granted AND l.pid = pg_catalog.pg_backend_pid() AND l.database = (SELECT d.oid FROM pg_catalog.pg_database d WHERE d.datname = pg_catalog.current_database())), m.dataset_id, m.activation_id, m.epoch, m.generation, m.phase = 'active', m.operation_id IS NOT NULL, EXISTS (SELECT FROM journal.budget_snapshot b WHERE b.seed_op_id IS NOT NULL) FROM (SELECT 1) AS one LEFT JOIN journal.journal_meta m ON true")
        .fetch_one(&mut *connection)
        .await?;
    let meta = meta_from(
        origin_from(row.try_get(1)?, row.try_get(2)?, row.try_get(3)?),
        row.try_get(4)?,
        row.try_get(5)?,
        row.try_get(6)?,
    );
    Ok(Guard {
        lock_held: row.try_get(0)?,
        meta,
        seed: super::seed_state::read(connection).await?,
    })
}

/// Counters of `(from, to]` with `txid < h`, aggregated on the server.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Applied {
    pub rows: i64,
    pub record_bytes: i64,
}

pub(crate) async fn apply(
    connection: &mut PgConnection,
    horizon: &str,
    from: Option<Position>,
    to: Position,
) -> Result<Applied, Error> {
    let row = match from {
        None => sqlx::query("WITH batch AS MATERIALIZED (SELECT e.organization_id, e.project_id, e.env_kind, e.source_class, e.bill_class, e.accepted_at, e.record_bytes FROM journal.event e WHERE e.txid < $1::xid8 AND (e.txid, e.seq) <= ($2::xid8, $3::bigint)), accepted AS (INSERT INTO journal.org_accepted_bytes AS a (organization_id, lane, bytes) SELECT l.organization_id, l.lane, pg_catalog.sum(l.record_bytes)::bigint FROM (SELECT organization_id, record_bytes, CASE WHEN env_kind = 1 AND bill_class <> 3 THEN 1::smallint ELSE 2::smallint END AS lane FROM batch) AS l GROUP BY l.organization_id, l.lane ON CONFLICT (organization_id, lane) DO UPDATE SET bytes = a.bytes + EXCLUDED.bytes RETURNING 1), quota AS (INSERT INTO journal.quota_usage AS q (organization_id, project_id, env_kind, source_class, bill_class, hour_utc, count) SELECT b.organization_id, b.project_id, b.env_kind, b.source_class, b.bill_class, pg_catalog.date_trunc('hour', b.accepted_at AT TIME ZONE 'UTC') AT TIME ZONE 'UTC', pg_catalog.count(*) FROM batch b GROUP BY 1, 2, 3, 4, 5, 6 ON CONFLICT (organization_id, project_id, env_kind, source_class, bill_class, hour_utc) DO UPDATE SET count = q.count + EXCLUDED.count RETURNING 1) SELECT (SELECT pg_catalog.count(*) FROM batch), (SELECT COALESCE(pg_catalog.sum(b.record_bytes), 0)::bigint FROM batch b), (SELECT pg_catalog.count(*) FROM accepted), (SELECT pg_catalog.count(*) FROM quota)")
            .bind(horizon)
            .bind(to.txid_text())
            .bind(to.seq)
            .fetch_one(&mut *connection)
            .await?,
        Some(from) => sqlx::query("WITH batch AS MATERIALIZED (SELECT e.organization_id, e.project_id, e.env_kind, e.source_class, e.bill_class, e.accepted_at, e.record_bytes FROM journal.event e WHERE e.txid < $1::xid8 AND (e.txid, e.seq) <= ($2::xid8, $3::bigint) AND (e.txid, e.seq) > ($4::xid8, $5::bigint)), accepted AS (INSERT INTO journal.org_accepted_bytes AS a (organization_id, lane, bytes) SELECT l.organization_id, l.lane, pg_catalog.sum(l.record_bytes)::bigint FROM (SELECT organization_id, record_bytes, CASE WHEN env_kind = 1 AND bill_class <> 3 THEN 1::smallint ELSE 2::smallint END AS lane FROM batch) AS l GROUP BY l.organization_id, l.lane ON CONFLICT (organization_id, lane) DO UPDATE SET bytes = a.bytes + EXCLUDED.bytes RETURNING 1), quota AS (INSERT INTO journal.quota_usage AS q (organization_id, project_id, env_kind, source_class, bill_class, hour_utc, count) SELECT b.organization_id, b.project_id, b.env_kind, b.source_class, b.bill_class, pg_catalog.date_trunc('hour', b.accepted_at AT TIME ZONE 'UTC') AT TIME ZONE 'UTC', pg_catalog.count(*) FROM batch b GROUP BY 1, 2, 3, 4, 5, 6 ON CONFLICT (organization_id, project_id, env_kind, source_class, bill_class, hour_utc) DO UPDATE SET count = q.count + EXCLUDED.count RETURNING 1) SELECT (SELECT pg_catalog.count(*) FROM batch), (SELECT COALESCE(pg_catalog.sum(b.record_bytes), 0)::bigint FROM batch b), (SELECT pg_catalog.count(*) FROM accepted), (SELECT pg_catalog.count(*) FROM quota)")
            .bind(horizon)
            .bind(to.txid_text())
            .bind(to.seq)
            .bind(from.txid_text())
            .bind(from.seq)
            .fetch_one(&mut *connection)
            .await?,
    };
    Ok(Applied {
        rows: row.try_get(0)?,
        record_bytes: row.try_get(1)?,
    })
}

/// NULL-safe CAS of `sampler_cursor` (R3: IS NOT DISTINCT FROM on every
/// column); true if exactly the expected row moved to `to`.
pub(crate) async fn move_cursor(
    connection: &mut PgConnection,
    expected: Cursor,
    to: Option<Position>,
) -> Result<bool, Error> {
    let (from_txid, from_seq) = position_binds(expected.position);
    let (to_txid, to_seq) = position_binds(to);
    let done = sqlx::query("UPDATE journal.sampler_cursor AS c SET txid = $6::xid8, seq = $7::bigint WHERE c.dataset_id IS NOT DISTINCT FROM $1::uuid AND c.activation_id IS NOT DISTINCT FROM $2::uuid AND c.epoch IS NOT DISTINCT FROM $3::integer AND c.txid IS NOT DISTINCT FROM $4::xid8 AND c.seq IS NOT DISTINCT FROM $5::bigint")
        .bind(expected.origin.dataset_id)
        .bind(expected.origin.activation_id)
        .bind(expected.origin.epoch)
        .bind(from_txid)
        .bind(from_seq)
        .bind(to_txid)
        .bind(to_seq)
        .execute(&mut *connection)
        .await?;
    Ok(done.rows_affected() == 1)
}

/// Inputs of the snapshot rows that the server cannot compute itself.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Published<'a> {
    pub key_bytes: i64,
    pub free_bytes: i64,
    pub mode: &'a str,
    pub horizon_lag_ms: i64,
    pub counted: Cursor,
}

/// Global and every organization row with one `written_at`; organization rows
/// carry the global fields of the same cycle. Seed fields and `quota` rows
/// are never touched. Returns (organization rows, `written_at`).
pub(crate) async fn publish(
    connection: &mut PgConnection,
    published: Published<'_>,
) -> Result<(i64, Option<DateTime<Utc>>), Error> {
    let txid = published
        .counted
        .position
        .map(|position| position.txid.to_string());
    let row = sqlx::query("WITH clock AS MATERIALIZED (SELECT pg_catalog.clock_timestamp() AS at), live AS MATERIALIZED (SELECT GREATEST(pg_catalog.count(*), 1)::bigint AS n FROM journal.ingest_heartbeat h, clock WHERE h.seen_at >= clock.at - interval '10 seconds'), lanes AS MATERIALIZED (SELECT a.organization_id, a.lane, GREATEST(a.bytes - COALESCE(p.bytes, 0), 0) AS unprocessed FROM journal.org_accepted_bytes a LEFT JOIN journal.org_processed_bytes p ON p.organization_id = a.organization_id AND p.lane = a.lane), keyed AS MATERIALIZED (SELECT k.organization_id, 225 * pg_catalog.sum(k.keys) AS key_bytes FROM journal.key_usage k GROUP BY k.organization_id), orgs AS MATERIALIZED (SELECT o.organization_id, COALESCE((SELECT pg_catalog.sum(x.unprocessed) FROM lanes x WHERE x.organization_id = o.organization_id), 0)::bigint AS unprocessed, COALESCE((SELECT pg_catalog.sum(x.unprocessed) FROM lanes x WHERE x.organization_id = o.organization_id AND x.lane = 2), 0)::bigint AS side, COALESCE((SELECT y.key_bytes FROM keyed y WHERE y.organization_id = o.organization_id), 0)::bigint AS key_bytes FROM (SELECT x.organization_id FROM lanes x UNION SELECT y.organization_id FROM keyed y UNION SELECT s.organization_id FROM journal.budget_snapshot s WHERE s.scope = 'organization') AS o), total AS MATERIALIZED (SELECT COALESCE(pg_catalog.sum(x.unprocessed), 0)::bigint AS unprocessed, COALESCE(pg_catalog.sum(x.unprocessed) FILTER (WHERE x.lane = 2), 0)::bigint AS side FROM lanes x), organization_rows AS (INSERT INTO journal.budget_snapshot AS s (scope, organization_id, unprocessed_bytes, organization_unprocessed_bytes, side_pool_bytes, organization_side_bytes, key_bytes, organization_key_bytes, free_bytes, mode, n_live, horizon_lag_ms, written_at) SELECT 'organization', o.organization_id, t.unprocessed, o.unprocessed, t.side, o.side, $1::bigint, o.key_bytes, $2::bigint, $3::text, l.n, $4::bigint, c.at FROM orgs o, total t, live l, clock c ON CONFLICT (scope, organization_id, env_kind, source_class, bill_class) DO UPDATE SET unprocessed_bytes = EXCLUDED.unprocessed_bytes, organization_unprocessed_bytes = EXCLUDED.organization_unprocessed_bytes, side_pool_bytes = EXCLUDED.side_pool_bytes, organization_side_bytes = EXCLUDED.organization_side_bytes, key_bytes = EXCLUDED.key_bytes, organization_key_bytes = EXCLUDED.organization_key_bytes, free_bytes = EXCLUDED.free_bytes, mode = EXCLUDED.mode, n_live = EXCLUDED.n_live, horizon_lag_ms = EXCLUDED.horizon_lag_ms, written_at = EXCLUDED.written_at RETURNING 1), global_row AS (INSERT INTO journal.budget_snapshot AS s (counted_epoch, counted_txid, scope, organization_id, unprocessed_bytes, organization_unprocessed_bytes, side_pool_bytes, organization_side_bytes, key_bytes, organization_key_bytes, free_bytes, mode, n_live, horizon_lag_ms, written_at) SELECT $5::integer, $6::text::xid8, 'global', NULL, t.unprocessed, t.unprocessed, t.side, t.side, $1::bigint, $1::bigint, $2::bigint, $3::text, l.n, $4::bigint, c.at FROM total t, live l, clock c ON CONFLICT (scope, organization_id, env_kind, source_class, bill_class) DO UPDATE SET counted_epoch = EXCLUDED.counted_epoch, counted_txid = EXCLUDED.counted_txid, unprocessed_bytes = EXCLUDED.unprocessed_bytes, organization_unprocessed_bytes = EXCLUDED.organization_unprocessed_bytes, side_pool_bytes = EXCLUDED.side_pool_bytes, organization_side_bytes = EXCLUDED.organization_side_bytes, key_bytes = EXCLUDED.key_bytes, organization_key_bytes = EXCLUDED.organization_key_bytes, free_bytes = EXCLUDED.free_bytes, mode = EXCLUDED.mode, n_live = EXCLUDED.n_live, horizon_lag_ms = EXCLUDED.horizon_lag_ms, written_at = EXCLUDED.written_at RETURNING s.written_at) SELECT (SELECT pg_catalog.count(*) FROM organization_rows), (SELECT g.written_at FROM global_row g)")
        .bind(published.key_bytes)
        .bind(published.free_bytes)
        .bind(published.mode)
        .bind(published.horizon_lag_ms)
        .bind(published.counted.origin.epoch)
        .bind(txid)
        .fetch_one(&mut *connection)
        .await?;
    Ok((row.try_get(0)?, row.try_get(1)?))
}

pub(crate) fn origin_from(
    dataset_id: Option<Uuid>,
    activation_id: Option<Uuid>,
    epoch: Option<i32>,
) -> Option<Origin> {
    Some(Origin {
        dataset_id: dataset_id?,
        activation_id: activation_id?,
        epoch: epoch?,
    })
}

/// `journal_meta` from its LEFT JOIN columns; `None` without a row.
fn meta_from(
    origin: Option<Origin>,
    generation: Option<i32>,
    active: Option<bool>,
    operation_pending: Option<bool>,
) -> Option<Meta> {
    Some(Meta {
        origin: origin?,
        generation: generation?,
        active: active?,
        operation_pending: operation_pending?,
    })
}

#[cfg(test)]
mod tests;

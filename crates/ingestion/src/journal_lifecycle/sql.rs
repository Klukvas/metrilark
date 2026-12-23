//! Every statement of the lifecycle: literal SQL, bind-only values, as the
//! actual `journal_maint` LOGIN. Leaf identifiers never reach SQL text: the
//! SECURITY INVOKER helpers create/stage leaves, DETACH/FINALIZE/DROP use the
//! fixed staged names. The exact texts are registered in
//! `scripts/ci/journal_policy.json` (`lifecycle_queries`).
use chrono::{DateTime, Utc};
use sqlx::Error;
use sqlx::PgPool;
use sqlx::Row as _;
use std::future::Future;
use std::time::Duration;
use uuid::Uuid;

/// Client limit of one lifecycle statement on its dedicated session: three
/// times the 5 s `statement_timeout` of the `journal_maint` role. The server
/// timeouts never fire while the network is silent, so without it a silent
/// primary would hold the pass and every due pair behind it (`dispatch_late`
/// once it wakes up). A DETACH or FINALIZE gets its own window plus this.
pub const CLIENT_TIMEOUT: Duration = Duration::from_secs(15);

/// A statement past its client limit is dropped: the error has no SQLSTATE,
/// so its outcome counts as unknown, as after a lost connection, and the
/// next step observes the catalog and the records again. The session whose
/// statement was dropped is not reused: the pool checks it on release and
/// closes it when it does not answer.
pub async fn within<T>(
    limit: Duration,
    statement: impl Future<Output = Result<T, Error>>,
) -> Result<T, Error> {
    tokio::time::timeout(limit, statement)
        .await
        .unwrap_or_else(|_| Err(Error::Io(std::io::ErrorKind::TimedOut.into())))
}

/// `within(CLIENT_TIMEOUT, ..)` at the end of a statement chain.
trait Bounded<T>: Future<Output = Result<T, Error>> + Send + Sized {
    fn bounded(self) -> impl Future<Output = Result<T, Error>> + Send
    where
        T: Send,
    {
        within(CLIENT_TIMEOUT, self)
    }
}

impl<T, F> Bounded<T> for F where F: Future<Output = Result<T, Error>> + Send {}

/// The session holds the lifecycle leader lock (10601, 3), taking it if free.
/// `journal.lifecycle_leader_try()` is idempotent: a held lock is not stacked.
pub async fn leader(pool: &PgPool) -> Result<bool, Error> {
    let row = sqlx::query("SELECT journal.lifecycle_leader_try()")
        .fetch_one(pool)
        .bounded()
        .await?;
    row.try_get(0)
}

/// Observe ownership on the actual dedicated primary session; never acquire it.
pub async fn owns_leader(pool: &PgPool) -> Result<bool, Error> {
    sqlx::query("SELECT EXISTS (SELECT FROM pg_catalog.pg_locks AS l WHERE l.locktype = 'advisory' AND l.pid = pg_catalog.pg_backend_pid() AND l.classid = 10601::oid AND l.objid = 3::oid AND l.objsubid = 2::int2 AND l.mode = 'ExclusiveLock' AND l.granted)")
        .fetch_one(pool)
        .bounded()
        .await?
        .try_get(0)
}

/// Primary clock and the journal state the lifecycle needs.
pub struct Meta {
    pub now: DateTime<Utc>,
    pub dataset_id: Uuid,
    pub active: bool,
    pub paused: bool,
}

/// The slot of the current primary (node-aware actor, 4-07 S19).
pub async fn active_slot(pool: &PgPool) -> Result<String, Error> {
    sqlx::query("SELECT m.active_slot FROM journal.journal_meta AS m")
        .fetch_one(pool)
        .bounded()
        .await?
        .try_get(0)
}

pub async fn meta(pool: &PgPool) -> Result<Meta, Error> {
    let row = sqlx::query("SELECT pg_catalog.clock_timestamp(), m.dataset_id, m.phase = 'active', m.maint_paused_at IS NOT NULL FROM journal.journal_meta AS m")
        .fetch_one(pool)
        .bounded()
        .await?;
    Ok(Meta {
        now: row.try_get(0)?,
        dataset_id: row.try_get(1)?,
        active: row.try_get(2)?,
        paused: row.try_get(3)?,
    })
}

pub async fn clock(pool: &PgPool) -> Result<DateTime<Utc>, Error> {
    sqlx::query("SELECT pg_catalog.clock_timestamp()")
        .fetch_one(pool)
        .bounded()
        .await?
        .try_get(0)
}

/// One partition of the three journal parents.
#[derive(Clone, Debug)]
pub struct Partition {
    pub oid: i64,
    pub parent: String,
    pub schema: String,
    pub pending: bool,
    pub lower: Option<DateTime<Utc>>,
    /// Exactly `FOR VALUES FROM (t) TO (t + 1 hour)` on a UTC hour.
    pub hourly: bool,
}

pub async fn partitions(pool: &PgPool) -> Result<Vec<Partition>, Error> {
    let rows = sqlx::query("SELECT c.oid::bigint, p.relname::text, n.nspname::text, h.inhdetachpending, b.lower, COALESCE(b.lower IS NOT NULL AND pg_catalog.pg_get_expr(c.relpartbound, c.oid) = pg_catalog.format('FOR VALUES FROM (%L) TO (%L)', b.lower, b.lower + interval '1 hour') AND pg_catalog.date_trunc('hour', pg_catalog.timezone('UTC', b.lower)) = pg_catalog.timezone('UTC', b.lower), false) FROM pg_catalog.pg_inherits AS h JOIN pg_catalog.pg_class AS c ON c.oid = h.inhrelid JOIN pg_catalog.pg_class AS p ON p.oid = h.inhparent JOIN pg_catalog.pg_namespace AS n ON n.oid = c.relnamespace CROSS JOIN LATERAL (SELECT pg_catalog.substring(pg_catalog.pg_get_expr(c.relpartbound, c.oid), '^FOR VALUES FROM [(]''([^'']+)''[)] TO [(]''[^'']+''[)]$')::timestamptz AS lower) AS b WHERE h.inhparent IN ('journal.event'::regclass, 'journal.dedup_event_key'::regclass, 'journal.dedup_business_key'::regclass) ORDER BY 2, 5")
        .fetch_all(pool)
        .bounded()
        .await?;
    rows.iter()
        .map(|row| {
            Ok(Partition {
                oid: row.try_get(0)?,
                parent: row.try_get(1)?,
                schema: row.try_get(2)?,
                pending: row.try_get(3)?,
                lower: row.try_get(4)?,
                hourly: row.try_get(5)?,
            })
        })
        .collect()
}

/// A staged keytable name is taken: a leaf renamed for its DETACH and not
/// dropped yet. A new capture beside it would be refused as `stage_failed`.
pub async fn staged_names_held(pool: &PgPool) -> Result<bool, Error> {
    sqlx::query("SELECT pg_catalog.to_regclass('journal_part.dedup_event_key_detaching') IS NOT NULL OR pg_catalog.to_regclass('journal_part.dedup_business_key_detaching') IS NOT NULL")
        .fetch_one(pool)
        .bounded()
        .await?
        .try_get(0)
}

/// (oid, attached, detach pending) of the given relations; absent: gone.
pub async fn leaf_states(pool: &PgPool, oids: &[i64]) -> Result<Vec<(i64, bool, bool)>, Error> {
    let rows = sqlx::query("SELECT c.oid::bigint, h.inhrelid IS NOT NULL, COALESCE(h.inhdetachpending, false) FROM pg_catalog.pg_class AS c LEFT JOIN pg_catalog.pg_inherits AS h ON h.inhrelid = c.oid WHERE c.oid = ANY ($1::bigint[]::oid[])")
        .bind(oids)
        .fetch_all(pool)
        .bounded()
        .await?;
    rows.iter()
        .map(|row| Ok((row.try_get(0)?, row.try_get(1)?, row.try_get(2)?)))
        .collect()
}

pub async fn create_leaf(pool: &PgPool, parent: &str, hour: DateTime<Utc>) -> Result<i64, Error> {
    sqlx::query("SELECT journal.lifecycle_create_leaf($1, $2)::bigint")
        .bind(parent)
        .bind(hour)
        .fetch_one(pool)
        .bounded()
        .await?
        .try_get(0)
}

pub async fn stage_leaf(pool: &PgPool, oid: i64) -> Result<String, Error> {
    sqlx::query("SELECT journal.lifecycle_stage_leaf($1::bigint::oid)")
        .bind(oid)
        .fetch_one(pool)
        .bounded()
        .await?
        .try_get(0)
}

/// The immutable manifest of the round (first call) or its exact retry.
pub async fn capture(
    pool: &PgPool,
    operation_id: Uuid,
    event_leaf: i64,
    business_leaf: i64,
) -> Result<bool, Error> {
    let row = sqlx::query("SELECT c.manifest_sha256, c.inventory_count, c.captured_at, c.exact_retry FROM journal.readback_capture($1, $2::bigint::oid, $3::bigint::oid) AS c")
        .bind(operation_id)
        .bind(event_leaf)
        .bind(business_leaf)
        .fetch_one(pool)
        .bounded()
        .await?;
    row.try_get(3)
}

/// (row_kind, item_no, fork, segment, size_bytes, header) of
/// `journal.readback_export`; items keep their inventory order.
pub struct ExportRow {
    pub row_kind: String,
    pub item_no: Option<i64>,
    pub fork: Option<String>,
    pub segment: Option<i64>,
    pub size_bytes: Option<i64>,
    pub header: Option<String>,
}

pub async fn export(
    pool: &PgPool,
    operation_id: Uuid,
    phase: &str,
) -> Result<Vec<ExportRow>, Error> {
    let rows = sqlx::query("SELECT e.row_kind, e.item_no, e.fork, e.segment, e.size_bytes, e.header FROM journal.readback_export($1, $2) AS e")
        .bind(operation_id)
        .bind(phase)
        .fetch_all(pool)
        .bounded()
        .await?;
    rows.iter()
        .map(|row| {
            Ok(ExportRow {
                row_kind: row.try_get(0)?,
                item_no: row.try_get(1)?,
                fork: row.try_get(2)?,
                segment: row.try_get(3)?,
                size_bytes: row.try_get(4)?,
                header: row.try_get(5)?,
            })
        })
        .collect()
}

/// (item_no, present, size) from `pg_stat_file` of the saved inventory only.
// Kept unformatted: the source boundary check needs the literal inside the call.
#[rustfmt::skip]
pub async fn sql_witness(
    pool: &PgPool,
    operation_id: Uuid,
) -> Result<Vec<(i64, bool, Option<i64>)>, Error> {
    let rows = sqlx::query("SELECT w.item_no, w.present, w.size_bytes FROM journal.readback_sql_witness($1) AS w")
    .bind(operation_id)
    .fetch_all(pool)
    .bounded()
    .await?;
    rows.iter()
        .map(|row| Ok((row.try_get(0)?, row.try_get(1)?, row.try_get(2)?)))
        .collect()
}

/// One append-only phase/result record.
pub struct Append<'a> {
    pub operation_id: Uuid,
    pub manifest_sha256: &'a [u8],
    pub phase: &'static str,
    pub node_slot: &'a str,
    pub node_incarnation: Uuid,
    pub result: &'static str,
    pub receipt: Option<(Uuid, [u8; 32])>,
    pub fence_lsn: Option<String>,
    pub replay_lsn: Option<String>,
}

// Kept unformatted: the source boundary check needs the literal inside the call.
#[rustfmt::skip]
pub async fn append(pool: &PgPool, record: Append<'_>) -> Result<Uuid, Error> {
    sqlx::query("SELECT journal.readback_append($1, $2, $3, $4, $5, $6, $7, $8, $9::pg_lsn, $10::pg_lsn)")
    .bind(record.operation_id)
    .bind(record.manifest_sha256)
    .bind(record.phase)
    .bind(record.node_slot)
    .bind(record.node_incarnation)
    .bind(record.result)
    .bind(record.receipt.map(|(id, _)| id))
    .bind(record.receipt.map(|(_, sha)| sha.to_vec()))
    .bind(record.fence_lsn)
    .bind(record.replay_lsn)
    .fetch_one(pool)
    .bounded()
    .await?
    .try_get(0)
}

/// Raises the DETACH session's statement/transaction/lock timeouts to the
/// remaining window (only this session, ADR-0001 §7); `RESET ALL` restores the
/// role values afterwards.
pub async fn detach(
    pool: &PgPool,
    leaf: usize,
    finalize: bool,
    timeout_ms: u64,
) -> Result<(), Error> {
    let mut connection = pool.acquire().await?;
    let timeout = format!("{timeout_ms}ms");
    sqlx::query("SELECT pg_catalog.set_config('statement_timeout', $1, false), pg_catalog.set_config('transaction_timeout', $1, false), pg_catalog.set_config('lock_timeout', $1, false)")
        .bind(&timeout)
        .execute(&mut *connection)
        .bounded()
        .await?;
    // The server ends the wait at the window; the client only outlasts it.
    let limit = Duration::from_millis(timeout_ms).saturating_add(CLIENT_TIMEOUT);
    let result = match (leaf, finalize) {
        (0, false) => within(limit, sqlx::query("ALTER TABLE journal.dedup_event_key DETACH PARTITION journal_part.dedup_event_key_detaching CONCURRENTLY").execute(&mut *connection)).await,
        (0, true) => within(limit, sqlx::query("ALTER TABLE journal.dedup_event_key DETACH PARTITION journal_part.dedup_event_key_detaching FINALIZE").execute(&mut *connection)).await,
        (_, false) => within(limit, sqlx::query("ALTER TABLE journal.dedup_business_key DETACH PARTITION journal_part.dedup_business_key_detaching CONCURRENTLY").execute(&mut *connection)).await,
        (_, true) => within(limit, sqlx::query("ALTER TABLE journal.dedup_business_key DETACH PARTITION journal_part.dedup_business_key_detaching FINALIZE").execute(&mut *connection)).await,
    };
    let broken = result
        .as_ref()
        .is_err_and(|error| error.as_database_error().is_none());
    let reset = if broken {
        Err(())
    } else {
        sqlx::query("RESET ALL")
            .execute(&mut *connection)
            .bounded()
            .await
            .map(|_| ())
            .map_err(|_| ())
    };
    if reset.is_err() {
        // A session that could not restore the role timeouts is never reused.
        connection.close_on_drop();
    }
    result.map(|_| ())
}

/// The literal DROP transaction: locks, exact capture retry under the locks,
/// DROP of both staged leaves. `before_commit` runs between DROP and COMMIT.
pub async fn drop_leaves<F, Fut>(
    pool: &PgPool,
    operation_id: Uuid,
    leaves: [i64; 2],
    before_commit: F,
) -> Result<(), Error>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let mut transaction = pool.begin().bounded().await?;
    sqlx::query("LOCK TABLE journal_part.dedup_event_key_detaching, journal_part.dedup_business_key_detaching IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *transaction)
        .bounded()
        .await?;
    sqlx::query("SELECT c.manifest_sha256, c.inventory_count, c.captured_at, c.exact_retry FROM journal.readback_capture($1, $2::bigint::oid, $3::bigint::oid) AS c")
        .bind(operation_id)
        .bind(leaves[0])
        .bind(leaves[1])
        .fetch_one(&mut *transaction)
        .bounded()
        .await?;
    sqlx::query("DROP TABLE journal_part.dedup_event_key_detaching, journal_part.dedup_business_key_detaching")
        .execute(&mut *transaction)
        .bounded()
        .await?;
    before_commit().await;
    transaction.commit().bounded().await
}

pub async fn flush_lsn(pool: &PgPool) -> Result<Option<String>, Error> {
    sqlx::query("SELECT pg_catalog.pg_current_wal_flush_lsn()::text")
        .fetch_one(pool)
        .bounded()
        .await?
        .try_get(0)
}

pub async fn replay_lsn(pool: &PgPool) -> Result<Option<String>, Error> {
    sqlx::query("SELECT pg_catalog.pg_last_wal_replay_lsn()::text")
        .fetch_one(pool)
        .bounded()
        .await?
        .try_get(0)
}

/// Captured rounds of the current dataset that neither completed nor
/// recorded a standby readback, oldest capture first, with no lookback
/// window (migration 202612020001).
// Kept unformatted: the source boundary check needs the literal inside the call.
#[rustfmt::skip]
pub async fn open_operations(pool: &PgPool) -> Result<Vec<(Uuid, DateTime<Utc>)>, Error> {
    let rows = sqlx::query("SELECT o.operation_id, o.captured_at FROM journal.readback_open_operations() AS o")
    .fetch_all(pool)
    .bounded()
    .await?;
    rows.iter()
        .map(|row| Ok((row.try_get(0)?, row.try_get(1)?)))
        .collect()
}

/// Sticky privacy close. Only `journal_maint` may execute the function.
pub async fn privacy_close(pool: &PgPool, reason: &str) -> Result<(), Error> {
    sqlx::query("SELECT journal.privacy_close($1)")
        .bind(reason)
        .execute(pool)
        .bounded()
        .await?;
    Ok(())
}

/// Retired-kid in-flight cut: true only when proven.
pub async fn writer_horizon(
    pool: &PgPool,
    writers_confirmed_at: DateTime<Utc>,
) -> Result<bool, Error> {
    sqlx::query("SELECT journal.readback_writer_horizon($1)")
        .bind(writers_confirmed_at)
        .fetch_one(pool)
        .bounded()
        .await?
        .try_get(0)
}

/// Latest old-kid accepted_at of one hour, read by journal_maint itself
/// (owner of the keytables; plan-time pruning to that hour's leaf).
pub async fn kid_max(
    pool: &PgPool,
    business: bool,
    kid: i16,
    hour: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>, Error> {
    let upper = hour + chrono::Duration::hours(1);
    let row = if business {
        sqlx::query("SELECT pg_catalog.max(k.accepted_at) FROM journal.dedup_business_key AS k WHERE k.kid = $1 AND k.accepted_at >= $2 AND k.accepted_at < $3")
            .bind(kid)
            .bind(hour)
            .bind(upper)
            .fetch_one(pool)
            .bounded()
            .await?
    } else {
        sqlx::query("SELECT pg_catalog.max(k.accepted_at) FROM journal.dedup_event_key AS k WHERE k.kid = $1 AND k.accepted_at >= $2 AND k.accepted_at < $3")
            .bind(kid)
            .bind(hour)
            .bind(upper)
            .fetch_one(pool)
            .bounded()
            .await?
    };
    row.try_get(0)
}

/// SQLSTATE of a server reply; never the driver text.
pub fn sqlstate(error: &Error) -> Option<String> {
    error
        .as_database_error()
        .and_then(|database| database.code())
        .map(|code| code.into_owned())
}

/// Natural checkpoints only: completed count and the configured timeout (s).
pub async fn checkpoints(pool: &PgPool) -> Result<(i64, i64), Error> {
    let row = sqlx::query("SELECT c.num_done, EXTRACT(EPOCH FROM pg_catalog.current_setting('checkpoint_timeout')::interval)::bigint FROM pg_catalog.pg_stat_checkpointer AS c")
        .fetch_one(pool)
        .bounded()
        .await?;
    Ok((row.try_get(0)?, row.try_get(1)?))
}

#[cfg(test)]
mod client_timeout_tests {
    use super::{CLIENT_TIMEOUT, Error, within};
    use crate::journal_lifecycle::LifecycleError;
    use std::time::Duration;

    /// A primary that never answers: the statement ends at its client limit
    /// with an error that has no SQLSTATE (outcome unknown).
    #[tokio::test(start_paused = true)]
    async fn a_silent_statement_ends_at_its_client_limit() {
        let started = tokio::time::Instant::now();
        let silent = std::future::pending::<Result<(), Error>>();
        let error = within(CLIENT_TIMEOUT, silent)
            .await
            .expect_err("a silent primary times out");
        assert_eq!(started.elapsed(), CLIENT_TIMEOUT);
        assert_eq!(
            LifecycleError::sql("meta")(error),
            LifecycleError::Sql {
                step: "meta",
                sqlstate: None
            }
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_inside_the_limit_passes_through() {
        let answer = async {
            tokio::time::sleep(Duration::from_secs(14)).await;
            Ok::<_, Error>(7)
        };
        assert_eq!(within(CLIENT_TIMEOUT, answer).await.expect("answer"), 7);
    }

    #[test]
    fn the_client_limit_outlasts_the_role_statement_timeout() {
        // journal_maint: statement_timeout 5 s (migration 202611160001).
        assert!(CLIENT_TIMEOUT >= Duration::from_secs(5) * 3);
    }
}

#[cfg(test)]
mod ownership_tests {
    use super::Error;
    use crate::journal_lifecycle::LifecycleError;

    #[test]
    fn row_not_found_has_no_sqlstate_and_does_not_prove_connection_loss() {
        assert_eq!(
            LifecycleError::sql("meta")(Error::RowNotFound),
            LifecycleError::Sql {
                step: "meta",
                sqlstate: None
            }
        );
    }
}

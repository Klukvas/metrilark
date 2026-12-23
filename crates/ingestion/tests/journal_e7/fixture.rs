//! Disposable E7 fixture. H is only created by `journal.bootstrap_dataset` and
//! only advanced by `journal.commit_processing`. Chain damage, restore floors
//! and ledger rows are postgres edits of the other tables, never of H.
//! Clearing `maint_paused_at` here is the fixture resetting itself, not
//! `resume-maint` (that command is 4-07 / 4-08).
use chrono::{DateTime, Utc};
use metrilark_ingestion::journal_cleanup::{Cleaner, CleanupError, CleanupLimits, Deleted};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use sqlx::{PgPool, Row as _};
use std::str::FromStr;
use std::time::Duration;
use tokio::sync::Mutex;
use uuid::Uuid;

const ORG: Uuid = Uuid::from_u128(0x7000_0000_0000_4000_8000_0000_0000_0e70);
const PROJECT: Uuid = Uuid::from_u128(0x8000_0000_0000_4000_8000_0000_0000_0e70);
/// An operation no round ever captured: the probe of the readback audit.
const CAPTURE_PROBE: Uuid = Uuid::from_u128(0x5000_0000_0000_4000_8000_0000_0000_0e71);

pub struct World {
    admin: PgPool,
    failover: PgPool,
    maint: Mutex<PgPool>,
    worker: Mutex<PgPool>,
}

impl World {
    pub async fn open() -> Self {
        let admin = connect("postgres", 2).await;
        reset(&admin).await;
        // worker_reader and failover are NOLOGIN in the product migrations.
        // journal_maint is LOGIN there, but an earlier gate on this cluster can
        // put it back. These logins are fixture-local and must exist before connect.
        Self::grant_fixture_roles(&admin).await;
        Self {
            failover: connect("failover", 1).await,
            maint: Mutex::new(connect("journal_maint", 1).await),
            worker: Mutex::new(connect("worker_reader", 1).await),
            admin,
        }
    }

    pub async fn old_hour(&self) -> DateTime<Utc> {
        self.hour_ending_before("2 hours").await
    }

    /// Closed for more than 5 minutes, and still inside a 3 hour retention,
    /// so only the byte hook can select it.
    pub async fn closed_but_young_hour(&self) -> DateTime<Utc> {
        self.hour_ending_before("2 hours").await
    }

    pub async fn create_event_hour(&self, hour: DateTime<Utc>) {
        let pool = self.maint.lock().await.clone();
        sqlx::query("SELECT journal.lifecycle_create_leaf('event', $1)")
            .bind(hour)
            .execute(&pool)
            .await
            .expect("create leaf");
    }

    pub async fn insert_events(&self, hour: DateTime<Utc>, count: i64) {
        sqlx::query(
            "INSERT INTO journal.event (accepted_at, organization_id, project_id, environment_id, env_kind, source_class, bill_class, event_id, generation, analytic_date, tariff_rules_version, schema_version, cleaner_version, payload_format, batch_index, record_bytes, late, clock_skew, has_business_key, payload) SELECT $1, $2, $3, gen_random_uuid(), 1, 1, 1, 'e7-' || lpad(g::text, 13, '0'), 1, ($1 AT TIME ZONE 'UTC')::date, 1, 1, 1, 1, 0, 121, false, false, false, convert_to('x', 'UTF8') FROM generate_series(1, $4) AS g",
        )
        .bind(hour)
        .bind(ORG)
        .bind(PROJECT)
        .bind(count)
        .execute(&self.admin)
        .await
        .expect("insert events");
    }

    pub async fn prepare_processed(&self, hour: DateTime<Utc>, count: i64) {
        self.create_event_hour(hour).await;
        self.insert_events(hour, count).await;
        let seq = self.max_seq().await;
        self.advance_to(seq, count).await;
        self.bound_at_row().await;
    }

    /// `rows` events in one hour; H advances only through the first `prefix` of them.
    pub async fn prepare_processed_prefix(&self, hour: DateTime<Utc>, rows: i64, prefix: i64) {
        self.create_event_hour(hour).await;
        self.insert_events(hour, rows).await;
        let seq: i64 = sqlx::query("SELECT seq FROM journal.event ORDER BY seq LIMIT 1 OFFSET $1")
            .bind(prefix - 1)
            .fetch_one(&self.admin)
            .await
            .expect("prefix row")
            .get(0);
        self.advance_to(seq, prefix).await;
    }

    pub async fn mark_unknown(&self) {
        let advanced = self.worker_call(UNKNOWN_SQL, None).await;
        assert!(!advanced, "unavailable must not move H");
    }

    pub async fn bound_at_row(&self) {
        exec(
            &self.admin,
            "INSERT INTO journal.sampler_cursor (dataset_id, activation_id, epoch, txid, seq) SELECT m.dataset_id, m.activation_id, m.generation, c.txid, c.seq FROM journal.journal_meta AS m CROSS JOIN journal.journal_cursor AS c ON CONFLICT (singleton) DO UPDATE SET dataset_id = EXCLUDED.dataset_id, activation_id = EXCLUDED.activation_id, epoch = EXCLUDED.epoch, txid = EXCLUDED.txid, seq = EXCLUDED.seq",
        )
        .await;
        exec(&self.admin, "DELETE FROM journal.ledger_position_history").await;
        exec(
            &self.admin,
            "INSERT INTO journal.ledger_position_history (dataset_id, activation_id, epoch, txid, seq, at) SELECT m.dataset_id, m.activation_id, m.generation, c.txid, c.seq, clock_timestamp() - interval '16 minutes' FROM journal.journal_meta AS m CROSS JOIN journal.journal_cursor AS c WHERE c.txid IS NOT NULL",
        )
        .await;
    }

    pub async fn clear_bounds(&self) {
        exec(&self.admin, "DELETE FROM journal.sampler_cursor").await;
        exec(&self.admin, "DELETE FROM journal.ledger_position_history").await;
    }

    pub async fn history_other_epoch(&self) {
        self.bound_at_row().await;
        exec(
            &self.admin,
            "UPDATE journal.ledger_position_history SET epoch = epoch + 1",
        )
        .await;
    }

    pub async fn history_age(&self, interval: &str) {
        let sql: &'static str = match interval {
            "1 minute" => {
                "UPDATE journal.ledger_position_history SET at = clock_timestamp() - interval '1 minute'"
            }
            other => panic!("unsupported history age {other}"),
        };
        exec(&self.admin, sql).await;
    }

    pub async fn rewind_ledger_behind_cursor(&self) {
        exec(
            &self.admin,
            "UPDATE journal.ledger_position_history SET seq = 0",
        )
        .await;
    }

    pub async fn restore_floor_at_last_row(&self) {
        exec(
            &self.admin,
            "UPDATE journal.journal_cursor AS c SET txid = e.txid, seq = e.seq, certificate_kind = 'restore_floor', prefix_receipt_id = gen_random_uuid(), timestamp_state = 'known', accepted_at = e.accepted_at FROM (SELECT txid, seq, accepted_at FROM journal.event ORDER BY seq DESC LIMIT 1) AS e",
        )
        .await;
        self.bound_at_row().await;
    }

    pub async fn advance_to_max_seq(&self) {
        let seq = self.max_seq().await;
        let from: i64 = sqlx::query("SELECT seq FROM journal.processing_highwater")
            .fetch_one(&self.admin)
            .await
            .expect("H seq")
            .get(0);
        self.advance_to(seq, seq - from).await;
        self.bound_at_row().await;
    }

    pub async fn fork(&self) {
        {
            self.maint.lock().await.close().await;
            self.worker.lock().await.close().await;
        }
        exec(
            &self.admin,
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE usename IN ('ingest_writer','worker_reader','ledger_journal','budget_sampler','journal_guard','journal_maint') AND pid <> pg_backend_pid()",
        )
        .await;
        exec(&self.failover, "SELECT journal.register_candidate(m.generation, m.activation_id, m.assignment_id, CASE m.active_slot WHEN 'slot_a' THEN 'slot_b' ELSE 'slot_a' END, gen_random_uuid(), gen_random_uuid()) FROM journal.journal_meta AS m").await;
        let operation: Uuid = sqlx::query("WITH ids AS (SELECT gen_random_uuid() AS operation, gen_random_uuid() AS receipt, gen_random_uuid() AS coverage) SELECT ids.operation AS id, journal.reserve_generation(m.generation, m.activation_id, m.assignment_id, ids.operation, jsonb_build_object('version', 1, 'dataset_id', m.dataset_id, 'parent_activation_id', m.activation_id, 'assignment_id', m.assignment_id, 'operation_id', ids.operation, 'target_slot', m.designated_target, 'target_incarnation', m.target_incarnation, 'receipt_id', ids.receipt, 'receipt_sha256', repeat('cd', 32), 'system_identifier', '7300000000000000001', 'parent_timeline', m.generation, 'child_timeline', m.generation + 1, 'fork_lsn', '0/3000060'::pg_lsn::text, 'surviving_bottom', h.txid IS NULL, 'surviving_txid', h.txid::text, 'surviving_seq', h.seq, 'coverage_id', ids.coverage, 'coverage_sha256', repeat('ef', 32), 'coverage_kind', 'monotone_highwater_suffix', 'closed_h', h.closed_h::text, 'certificate_kind', CASE WHEN h.closed_h IS NULL THEN 'bootstrap' ELSE 'monotone_processed' END, 'coverage_bytes', 0, 'coverage_rows', 0)) FROM ids CROSS JOIN journal.journal_meta AS m CROSS JOIN journal.processing_highwater AS h")
            .fetch_one(&self.failover)
            .await
            .expect("reserve")
            .get(0);
        sqlx::query(
            "SELECT journal.publish_generation((SELECT generation FROM journal.journal_meta), $1)",
        )
        .bind(operation)
        .execute(&self.failover)
        .await
        .expect("publish");
        *self.maint.lock().await = connect("journal_maint", 1).await;
        *self.worker.lock().await = connect("worker_reader", 1).await;
    }

    pub async fn break_chain(&self, kind: &str) {
        let statements: &[&str] = match kind {
            "missing" => &["DELETE FROM journal.generation_lineage"],
            "sibling" => {
                &["UPDATE journal.generation_lineage SET parent_activation_id = gen_random_uuid()"]
            }
            "cycle" => &[
                "ALTER TABLE journal.generation_lineage DROP CONSTRAINT generation_lineage_activation_distinct_check",
                "UPDATE journal.generation_lineage SET parent_activation_id = child_activation_id",
            ],
            "ambiguous" => &[
                "ALTER TABLE journal.generation_lineage DROP CONSTRAINT generation_lineage_pkey",
                "INSERT INTO journal.generation_lineage (dataset_id, parent_activation_id, child_activation_id, assignment_id, operation_id, target_slot, target_incarnation, coverage_kind, certificate_kind, closed_h, parent_generation, child_generation, system_identifier, parent_timeline, child_timeline, fork_lsn, surviving_bottom, surviving_txid, surviving_seq, receipt_id, coverage_id, coverage_bytes, coverage_rows, receipt_sha256, coverage_sha256) SELECT dataset_id, parent_activation_id, child_activation_id, gen_random_uuid(), gen_random_uuid(), target_slot, gen_random_uuid(), coverage_kind, certificate_kind, closed_h, parent_generation + 1, child_generation + 1, system_identifier, parent_timeline, child_timeline, fork_lsn, surviving_bottom, surviving_txid, surviving_seq, gen_random_uuid(), gen_random_uuid(), coverage_bytes, coverage_rows, receipt_sha256, coverage_sha256 FROM journal.generation_lineage LIMIT 1",
            ],
            "corrupt" => &[
                "ALTER TABLE journal.generation_lineage DROP CONSTRAINT generation_lineage_receipt_sha256_check",
                "UPDATE journal.generation_lineage SET receipt_sha256 = substring(receipt_sha256 FROM 1 FOR 31)",
            ],
            "receipt_mismatch" => {
                &["UPDATE journal.generation_lineage SET receipt_id = gen_random_uuid()"]
            }
            other => panic!("unknown chain break {other}"),
        };
        for sql in statements {
            exec(&self.admin, sql).await;
        }
    }

    pub async fn retarget_bounds_to_current_meta(&self) {
        for sql in [
            "UPDATE journal.journal_cursor AS c SET dataset_id = m.dataset_id, activation_id = m.activation_id, epoch = m.generation FROM journal.journal_meta AS m",
            "UPDATE journal.sampler_cursor AS s SET dataset_id = m.dataset_id, activation_id = m.activation_id, epoch = m.generation FROM journal.journal_meta AS m",
            "UPDATE journal.ledger_position_history AS t SET dataset_id = m.dataset_id, activation_id = m.activation_id, epoch = m.generation FROM journal.journal_meta AS m",
        ] {
            exec(&self.admin, sql).await;
        }
    }

    pub async fn pause_for(&self, interval: &str) {
        sqlx::query("UPDATE journal.journal_meta SET maint_paused_at = clock_timestamp() - $1::interval, maint_pause_reason = 'e7'")
            .bind(interval)
            .execute(&self.admin)
            .await
            .expect("pause");
    }

    pub async fn unpause_for_test_only(&self) {
        exec(
            &self.admin,
            "UPDATE journal.journal_meta SET maint_paused_at = NULL, maint_pause_reason = NULL",
        )
        .await;
    }

    pub async fn insert_quota(&self, hour: DateTime<Utc>) {
        sqlx::query("INSERT INTO journal.quota_usage (organization_id, project_id, env_kind, source_class, bill_class, hour_utc, count) VALUES ($1, $2, 1, 1, 1, $3, 1)")
            .bind(ORG)
            .bind(PROJECT)
            .bind(hour)
            .execute(&self.admin)
            .await
            .expect("quota");
    }

    pub async fn delete(
        &self,
        hour: DateTime<Utc>,
        break_glass: bool,
    ) -> Result<Deleted, CleanupError> {
        let pool = self.maint.lock().await.clone();
        Cleaner::new(pool).delete(hour, None, break_glass).await
    }

    pub async fn count(&self, hour: DateTime<Utc>) -> i64 {
        let pool = self.maint.lock().await.clone();
        Cleaner::new(pool).count(hour).await.expect("count")
    }

    pub async fn cleaner(&self, limits: CleanupLimits) -> Cleaner {
        Cleaner::with_limits(self.maint.lock().await.clone(), limits)
    }

    /// SQLSTATE of `journal.readback_capture` for two oids that are no
    /// leaves, called as the lifecycle leader on a session of its own. Past
    /// the catalog audit the leaf shape refuses them (MR004); a catalog the
    /// audit does not accept is refused before that (MR010).
    pub async fn capture_refusal(&self) -> String {
        let pool = connect("journal_maint", 1).await;
        let mut session = pool.acquire().await.expect("lifecycle session");
        let leads: bool = sqlx::query("SELECT journal.lifecycle_leader_try()")
            .fetch_one(&mut *session)
            .await
            .expect("lifecycle leader")
            .get(0);
        assert!(leads, "nothing else leads the lifecycle in this fixture");
        let refusal = sqlx::query("SELECT * FROM journal.readback_capture($1, 1::oid, 2::oid)")
            .bind(CAPTURE_PROBE)
            .fetch_all(&mut *session)
            .await
            .expect_err("the probe oids are no leaves");
        drop(session);
        pool.close().await;
        refusal
            .as_database_error()
            .and_then(|error| error.code())
            .map_or_else(|| refusal.to_string(), |code| code.into_owned())
    }

    /// Where the leaf staged by the cleanup is: attached, pending, detached or gone.
    pub async fn staged_leaf(&self) -> String {
        sqlx::query("SELECT CASE WHEN c.oid IS NULL THEN 'gone' WHEN h.inhrelid IS NULL THEN 'detached' WHEN h.inhdetachpending THEN 'pending' ELSE 'attached' END FROM (SELECT 1) AS one LEFT JOIN pg_catalog.pg_class AS c ON c.oid = pg_catalog.to_regclass('journal_part.event_detaching') LEFT JOIN pg_catalog.pg_inherits AS h ON h.inhrelid = c.oid")
            .fetch_one(&self.admin)
            .await
            .expect("staged leaf")
            .get(0)
    }

    /// A transaction that holds a read lock on `journal.event`: DETACH
    /// CONCURRENTLY marks its leaf pending and then waits for it to end.
    /// Only the parent is locked, so the cleanup can still rename the leaf.
    pub async fn event_reader(&self) -> sqlx::Transaction<'static, sqlx::Postgres> {
        let mut reader = self.admin.begin().await.expect("reader");
        sqlx::query("LOCK TABLE ONLY journal.event IN ACCESS SHARE MODE")
            .execute(&mut *reader)
            .await
            .expect("read lock");
        reader
    }

    /// Ends the cleanup session while its DETACH CONCURRENTLY waits for the
    /// reader, as a worker that died there would leave it.
    pub async fn terminate_waiting_detach(&self) {
        for _ in 0..400 {
            let terminated: Option<bool> = sqlx::query_scalar("SELECT pg_catalog.pg_terminate_backend(a.pid) FROM pg_catalog.pg_stat_activity AS a WHERE a.usename = 'journal_maint' AND a.state = 'active' AND a.query LIKE 'ALTER TABLE journal.event DETACH PARTITION journal_part.event_detaching CONCURRENTLY%' AND EXISTS (SELECT FROM pg_catalog.pg_inherits AS h WHERE h.inhrelid = pg_catalog.to_regclass('journal_part.event_detaching') AND h.inhdetachpending)")
                .fetch_optional(&self.admin)
                .await
                .expect("waiting detach");
            if terminated == Some(true) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the cleanup never waited in its DETACH");
    }

    pub async fn event_count(&self) -> i64 {
        scalar(&self.admin, "SELECT count(*)::bigint FROM journal.event").await
    }

    pub async fn max_seq(&self) -> i64 {
        scalar(
            &self.admin,
            "SELECT COALESCE(max(seq), 0)::bigint FROM journal.event",
        )
        .await
    }

    pub async fn cursor_seq(&self) -> i64 {
        scalar(&self.admin, "SELECT seq FROM journal.journal_cursor").await
    }

    pub async fn quota_count(&self) -> i64 {
        scalar(
            &self.admin,
            "SELECT count(*)::bigint FROM journal.quota_usage",
        )
        .await
    }

    pub async fn highwater(&self) -> String {
        sqlx::query("SELECT concat_ws('|', dataset_id::text, origin_activation_id::text, epoch::text, txid::text, seq::text, closed_h::text, ancestry_receipt_id::text, exposure_state, exposure_txid::text, exposure_seq::text) FROM journal.processing_highwater")
            .fetch_one(&self.admin)
            .await
            .expect("highwater")
            .get(0)
    }

    pub async fn forward_leaf_exists(&self) -> bool {
        flag(&self.admin, "SELECT EXISTS (SELECT FROM pg_catalog.pg_inherits AS h JOIN pg_catalog.pg_class AS c ON c.oid = h.inhrelid CROSS JOIN LATERAL (SELECT pg_catalog.substring(pg_catalog.pg_get_expr(c.relpartbound, c.oid), '^FOR VALUES FROM [(]''([^'']+)''[)] TO [(]''[^'']+''[)]$')::timestamptz AS lower) AS b WHERE h.inhparent = 'journal.event'::regclass AND b.lower >= (date_trunc('hour', clock_timestamp() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC') + interval '1 hour')").await
    }

    pub async fn hour_leaf_exists(&self, hour: DateTime<Utc>) -> bool {
        sqlx::query("SELECT to_regclass('journal_part.event_p' || to_char(timezone('UTC', $1), 'YYYYMMDDHH24')) IS NOT NULL OR to_regclass('journal_part.event_detaching') IS NOT NULL")
            .bind(hour)
            .fetch_one(&self.admin)
            .await
            .expect("leaf")
            .get(0)
    }

    pub async fn maint_update_highwater(&self) -> Result<String, String> {
        let pool = self.maint.lock().await.clone();
        match sqlx::query("UPDATE journal.processing_highwater SET seq = seq")
            .execute(&pool)
            .await
        {
            Ok(_) => Err("update succeeded".to_owned()),
            Err(error) => Ok(error.to_string()),
        }
    }

    pub async fn candidate_above_ceiling(&self) -> String {
        let pool = self.maint.lock().await.clone();
        let mut conn = pool.acquire().await.expect("maint conn");
        // Direct advisory functions are revoked (2-31): the key comes from the
        // cleanup leader function, waiting while another session holds it.
        let mut led = false;
        for _ in 0..300 {
            led = sqlx::query_scalar("SELECT journal.cleanup_leader_try()")
                .fetch_one(&mut *conn)
                .await
                .expect("lock");
            if led {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(
            led,
            "the cleanup key (10601, 4) stays held by another session"
        );
        sqlx::query("BEGIN ISOLATION LEVEL REPEATABLE READ")
            .execute(&mut *conn)
            .await
            .expect("begin");
        let error = sqlx::query("SELECT * FROM journal.cleanup_candidate(259201, 8589934593)")
            .fetch_one(&mut *conn)
            .await
            .expect_err("ceiling")
            .to_string();
        let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
        let _ = sqlx::query("SELECT journal.cleanup_leader_release()")
            .execute(&mut *conn)
            .await;
        error
    }

    async fn hour_ending_before(&self, interval: &str) -> DateTime<Utc> {
        let sql: &'static str = match interval {
            "2 hours" => {
                "SELECT (date_trunc('hour', clock_timestamp() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC') - interval '2 hours'"
            }
            other => panic!("unsupported hour offset {other}"),
        };
        sqlx::query(sql)
            .fetch_one(&self.admin)
            .await
            .expect("hour")
            .get(0)
    }

    async fn advance_to(&self, seq: i64, rows: i64) {
        let advanced: bool = self.worker_call(ADVANCE_SQL, Some((seq, rows))).await;
        assert!(advanced, "commit_processing did not advance H to seq {seq}");
    }

    async fn worker_call(&self, sql: &'static str, args: Option<(i64, i64)>) -> bool {
        let pool = self.worker.lock().await.clone();
        let mut conn = pool.acquire().await.expect("worker conn");
        let led: bool = sqlx::query_scalar("SELECT journal.processing_leader_try()")
            .fetch_one(&mut *conn)
            .await
            .expect("worker lock");
        assert!(led, "the worker key (10601, 1) is held by another session");
        let row = if let Some((seq, rows)) = args {
            sqlx::query(sql)
                .bind(seq)
                .bind(rows)
                .fetch_one(&mut *conn)
                .await
        } else {
            sqlx::query(sql).fetch_one(&mut *conn).await
        };
        row.expect("commit_processing").get(0)
    }

    async fn grant_fixture_roles(admin: &PgPool) {
        for sql in [
            "ALTER ROLE journal_maint LOGIN",
            "ALTER ROLE worker_reader LOGIN",
            "ALTER ROLE failover LOGIN",
            "DO $grant$ BEGIN EXECUTE format('GRANT CONNECT ON DATABASE %I TO journal_maint, worker_reader, failover', current_database()); END $grant$",
            "GRANT USAGE ON SCHEMA journal TO worker_reader, failover",
            "GRANT SELECT ON journal.journal_meta, journal.journal_cursor, journal.processing_highwater, journal.generation_lineage, journal.event TO worker_reader, failover",
            "GRANT EXECUTE ON FUNCTION journal.commit_processing(uuid, uuid, integer, xid8, bigint, xid8, bigint, timestamptz, timestamptz, bigint, xid8, uuid, jsonb) TO worker_reader",
            // 2-31: the worker key (10601, 1) only through its leader function (grant of 3-02).
            "GRANT EXECUTE ON FUNCTION journal.processing_leader_try() TO worker_reader",
            "GRANT EXECUTE ON FUNCTION journal.register_candidate(integer, uuid, uuid, text, uuid, uuid), journal.reserve_generation(integer, uuid, uuid, uuid, jsonb), journal.publish_generation(integer, uuid) TO failover",
        ] {
            exec(admin, sql).await;
        }
    }
}

const ADVANCE_SQL: &str = "WITH meta AS (SELECT * FROM journal.journal_meta), high AS (SELECT * FROM journal.processing_highwater), cur AS (SELECT * FROM journal.journal_cursor), row AS (SELECT txid, seq, accepted_at FROM journal.event WHERE seq = $1), snap AS (SELECT pg_catalog.pg_snapshot_xmin(pg_catalog.pg_current_snapshot()) AS horizon), cycle AS (SELECT gen_random_uuid() AS id) SELECT journal.commit_processing((SELECT dataset_id FROM meta), (SELECT activation_id FROM meta), (SELECT generation FROM meta), (SELECT txid FROM cur), (SELECT seq FROM cur), (SELECT txid FROM row), (SELECT seq FROM row), (SELECT accepted_at FROM row), (SELECT accepted_at FROM row), (SELECT registry_seq FROM cur), (SELECT horizon FROM snap), (SELECT id FROM cycle), jsonb_build_object('version', 1, 'cycle_id', (SELECT id FROM cycle), 'from_seq', (SELECT exposure_seq FROM high), 'from_txid', (SELECT exposure_txid::text FROM high), 'min_accepted_at', (SELECT to_char(accepted_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') FROM row), 'mode', 'advancing', 'observed_h', (SELECT horizon::text FROM snap), 'previous_floor_p', (SELECT CASE WHEN qualified_floor_p IS NULL THEN NULL ELSE to_char(qualified_floor_p AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') END FROM high), 'reason', NULL, 'row_count', $2::bigint, 'source_activation_id', (SELECT activation_id FROM meta), 'source_dataset_id', (SELECT dataset_id FROM meta), 'source_epoch', (SELECT generation FROM meta), 'to_seq', (SELECT seq FROM row), 'to_txid', (SELECT txid::text FROM row)))";

const UNKNOWN_SQL: &str = "WITH meta AS (SELECT * FROM journal.journal_meta), high AS (SELECT * FROM journal.processing_highwater), cur AS (SELECT * FROM journal.journal_cursor), cycle AS (SELECT gen_random_uuid() AS id) SELECT journal.commit_processing((SELECT dataset_id FROM meta), (SELECT activation_id FROM meta), (SELECT generation FROM meta), (SELECT txid FROM cur), (SELECT seq FROM cur), (SELECT txid FROM cur), (SELECT seq FROM cur), (SELECT accepted_at FROM cur), (SELECT processed_until FROM cur), (SELECT registry_seq FROM cur), (SELECT closed_h FROM high), (SELECT id FROM cycle), jsonb_build_object('version', 1, 'cycle_id', (SELECT id FROM cycle), 'from_seq', (SELECT exposure_seq FROM high), 'from_txid', (SELECT exposure_txid::text FROM high), 'min_accepted_at', NULL, 'mode', 'unavailable', 'observed_h', (SELECT closed_h::text FROM high), 'previous_floor_p', (SELECT CASE WHEN qualified_floor_p IS NULL THEN NULL ELSE to_char(qualified_floor_p AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') END FROM high), 'reason', 'unknown_continuity', 'row_count', 0, 'source_activation_id', (SELECT activation_id FROM meta), 'source_dataset_id', (SELECT dataset_id FROM meta), 'source_epoch', (SELECT generation FROM meta), 'to_seq', (SELECT exposure_seq FROM high), 'to_txid', (SELECT exposure_txid::text FROM high)))";

async fn reset(admin: &PgPool) {
    // The E3 fixture's leaves live in schema journal (`e3_*`), product leaves
    // in journal_part. Indexes share those schemas, and DROP TABLE on an
    // index name errors, so only child tables are dropped. A pending DETACH
    // is finalized first.
    exec(
        admin,
        "DO $reset$ DECLARE rel record; n bigint; BEGIN PERFORM pg_catalog.pg_terminate_backend(pid) FROM pg_catalog.pg_stat_activity WHERE usename IN ('ingest_writer','worker_reader','ledger_journal','budget_sampler','journal_guard','journal_maint','failover') AND pid <> pg_catalog.pg_backend_pid(); FOR rel IN SELECT n.nspname, c.relname, p.relname AS parent_name, h.inhdetachpending AS pending FROM pg_catalog.pg_inherits AS h JOIN pg_catalog.pg_class AS c ON c.oid = h.inhrelid JOIN pg_catalog.pg_namespace AS n ON n.oid = c.relnamespace JOIN pg_catalog.pg_class AS p ON p.oid = h.inhparent JOIN pg_catalog.pg_namespace AS pn ON pn.oid = p.relnamespace WHERE pn.nspname = 'journal' AND c.relkind = 'r' LOOP IF rel.pending THEN EXECUTE format('ALTER TABLE journal.%I DETACH PARTITION %I.%I FINALIZE', rel.parent_name, rel.nspname, rel.relname); END IF; EXECUTE format('DROP TABLE IF EXISTS %I.%I CASCADE', rel.nspname, rel.relname); END LOOP; FOR rel IN SELECT c.relname FROM pg_catalog.pg_class AS c JOIN pg_catalog.pg_namespace AS n ON n.oid = c.relnamespace WHERE n.nspname = 'journal_part' AND c.relkind = 'r' LOOP EXECUTE format('DROP TABLE IF EXISTS journal_part.%I CASCADE', rel.relname); END LOOP; EXECUTE (SELECT 'TRUNCATE ' || string_agg(format('%I.%I', n.nspname, c.relname), ', ') || ' RESTART IDENTITY CASCADE' FROM pg_catalog.pg_class AS c JOIN pg_catalog.pg_namespace AS n ON n.oid = c.relnamespace WHERE n.nspname = 'journal' AND c.relkind IN ('r', 'p')); IF NOT EXISTS (SELECT FROM pg_catalog.pg_constraint WHERE conname = 'generation_lineage_pkey') THEN ALTER TABLE journal.generation_lineage ADD CONSTRAINT generation_lineage_pkey PRIMARY KEY (child_activation_id); END IF; IF NOT EXISTS (SELECT FROM pg_catalog.pg_constraint WHERE conname = 'generation_lineage_activation_distinct_check') THEN ALTER TABLE journal.generation_lineage ADD CONSTRAINT generation_lineage_activation_distinct_check CHECK (child_activation_id <> parent_activation_id); END IF; IF NOT EXISTS (SELECT FROM pg_catalog.pg_constraint WHERE conname = 'generation_lineage_receipt_sha256_check') THEN ALTER TABLE journal.generation_lineage ADD CONSTRAINT generation_lineage_receipt_sha256_check CHECK (octet_length(receipt_sha256) = 32); END IF; FOR rel IN SELECT c.relname FROM pg_catalog.pg_class AS c JOIN pg_catalog.pg_namespace AS n ON n.oid = c.relnamespace WHERE n.nspname = 'journal' AND c.relkind = 'S' LOOP EXECUTE format('ALTER SEQUENCE journal.%I MINVALUE 1 MAXVALUE 1099511627776 START WITH 1 RESTART WITH 1 INCREMENT BY 1 CACHE 1 NO CYCLE', rel.relname); EXECUTE format('SELECT pg_catalog.setval(%L::regclass, 1, false)', 'journal.' || rel.relname); EXECUTE format('SELECT is_called::int FROM journal.%I', rel.relname) INTO n; IF n <> 0 THEN RAISE EXCEPTION 'reset: sequence % is_called', rel.relname; END IF; END LOOP; IF EXISTS (SELECT FROM pg_catalog.pg_inherits AS i JOIN pg_catalog.pg_class AS c ON c.oid = i.inhparent WHERE c.relnamespace = 'journal'::regnamespace) THEN RAISE EXCEPTION 'reset: partition or index inheritance remains'; END IF; FOR rel IN SELECT c.relname FROM pg_catalog.pg_class AS c WHERE c.relnamespace = 'journal'::regnamespace AND c.relkind IN ('r', 'p') LOOP EXECUTE format('SELECT count(*) FROM journal.%I', rel.relname) INTO n; IF n <> 0 THEN RAISE EXCEPTION 'reset: rows remain in %', rel.relname; END IF; END LOOP; END $reset$",
    )
    .await;
    exec(admin, "SELECT journal.bootstrap_dataset()").await;
}

async fn connect(role: &str, max: u32) -> PgPool {
    let admin = std::env::var("METRILARK_E3_ADMIN_URL").expect("METRILARK_E3_ADMIN_URL");
    let url = admin.replacen("://postgres@", &format!("://{role}@"), 1);
    let options = PgConnectOptions::from_str(&url)
        .expect("url")
        .ssl_mode(PgSslMode::Disable);
    PgPoolOptions::new()
        .max_connections(max)
        .acquire_timeout(Duration::from_secs(30))
        .connect_with(options)
        .await
        .unwrap_or_else(|error| panic!("connect {role}: {error}"))
}

async fn exec(pool: &PgPool, sql: &'static str) {
    sqlx::query(sql)
        .execute(pool)
        .await
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

async fn scalar(pool: &PgPool, sql: &'static str) -> i64 {
    sqlx::query(sql)
        .fetch_one(pool)
        .await
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .get(0)
}

async fn flag(pool: &PgPool, sql: &'static str) -> bool {
    sqlx::query(sql)
        .fetch_one(pool)
        .await
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .get(0)
}

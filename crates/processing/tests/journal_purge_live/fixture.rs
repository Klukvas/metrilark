//! Disposable journal for the `journal_purge` live tests (4-06 S7).
//!
//! `scripts/ci/journal_purge.py` clones the migrated journal-schema database
//! per test and passes it in `METRILARK_PURGE_JOURNAL_*` (trust auth). The
//! fixture empties the clone, runs `bootstrap_dataset`, creates one hourly
//! leaf per purged table and seeds rows as `postgres`. H only moves through
//! `commit_processing` as `worker_reader`; the sampler cursor and the ledger
//! history are fixture rows, as in the E7 cleanup fixture.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use chrono::{DateTime, Utc};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection, PgConnection, PgPool, Row as _};
use uuid::Uuid;

/// The three purged tables, in the step's order.
pub const PURGED: [&str; 3] = ["event", "dedup_event_key", "dedup_business_key"];

pub struct World {
    admin: PgPool,
    hour: DateTime<Utc>,
}

impl World {
    pub async fn open() -> Self {
        let admin = PgPoolOptions::new()
            .max_connections(2)
            .connect_with(options("postgres"))
            .await
            .expect("postgres on the purge clone");
        exec(&admin, RESET_SQL).await;
        exec(&admin, "SELECT journal.bootstrap_dataset()").await;
        let hour: DateTime<Utc> = sqlx::query(
            "SELECT (date_trunc('hour', clock_timestamp() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC') - interval '2 hours'",
        )
        .fetch_one(&admin)
        .await
        .expect("hour")
        .get(0);
        let mut maint = Self::maint().await;
        for parent in PURGED {
            sqlx::query("SELECT journal.lifecycle_create_leaf($1, $2)")
                .bind(parent)
                .bind(hour)
                .execute(&mut maint)
                .await
                .unwrap_or_else(|error| panic!("leaf {parent}: {error}"));
        }
        Self { admin, hour }
    }

    pub fn hour(&self) -> DateTime<Utc> {
        self.hour
    }

    /// A dedicated `journal_maint` session, as the deletion runner holds one.
    pub async fn maint() -> PgConnection {
        PgConnection::connect_with(&options("journal_maint"))
            .await
            .expect("journal_maint LOGIN")
    }

    /// A pool of `role` on the clone, as the worker's deletion runner opens
    /// one (the 4-06 S21 end-to-end tests).
    #[allow(dead_code)] // the worker's deletion_e2e_live only
    pub async fn pool(role: &str) -> PgPool {
        PgPoolOptions::new()
            .max_connections(2)
            .connect_with(options(role))
            .await
            .unwrap_or_else(|error| panic!("pool {role}: {error}"))
    }

    /// The cursor passed every registry entry up to `seq`: the end-to-end
    /// tests run no processing cycle that would carry the number.
    #[allow(dead_code)] // the worker's deletion_e2e_live only
    pub async fn cursor_registry_at(&self, seq: i64) {
        sqlx::query("UPDATE journal.journal_cursor SET registry_seq = $1")
            .bind(seq)
            .execute(&self.admin)
            .await
            .expect("cursor registry_seq");
    }

    pub async fn connect(role: &str) -> PgConnection {
        PgConnection::connect_with(&options(role))
            .await
            .unwrap_or_else(|error| panic!("connect {role}: {error}"))
    }

    pub async fn insert_events(&self, scope: &Entity, count: i64) {
        sqlx::query(
            "INSERT INTO journal.event (accepted_at, organization_id, project_id, environment_id, env_kind, source_class, bill_class, event_id, generation, analytic_date, tariff_rules_version, schema_version, cleaner_version, payload_format, batch_index, record_bytes, late, clock_skew, has_business_key, payload) SELECT $1 + interval '1 minute', $2, $3, $4, 1, 1, 1, 'purge-' || lpad(g::text, 13, '0'), 1, ($1 AT TIME ZONE 'UTC')::date, 1, 1, 1, 1, 0, 121, false, false, false, convert_to('x', 'UTF8') FROM generate_series(1, $5) AS g",
        )
        .bind(self.hour)
        .bind(scope.organization_id)
        .bind(scope.project_id)
        .bind(scope.environment_id)
        .bind(count)
        .execute(&self.admin)
        .await
        .expect("insert events");
    }

    pub async fn insert_keys(&self, scope: &Entity, event_keys: i64, business_keys: i64) {
        sqlx::query(
            "INSERT INTO journal.dedup_event_key (environment_id, source_class, event_id, accepted_at, organization_id, fp_tag, kid, fp_v, cleaner_version) SELECT $1, 1, 'purge-' || lpad(g::text, 13, '0'), $2 + interval '1 minute', $3, decode(repeat('00', 16), 'hex'), 1, 1, 1 FROM generate_series(1, $4) AS g",
        )
        .bind(scope.environment_id)
        .bind(self.hour)
        .bind(scope.organization_id)
        .bind(event_keys)
        .execute(&self.admin)
        .await
        .expect("insert event keys");
        sqlx::query(
            "INSERT INTO journal.dedup_business_key (environment_id, name, bk_tag, kid, accepted_at, organization_id, original_event_id) SELECT $1, 'order', decode(lpad(to_hex(g), 32, '0'), 'hex'), 1, $2 + interval '1 minute', $3, 'purge-' || lpad(g::text, 13, '0') FROM generate_series(1, $4) AS g",
        )
        .bind(scope.environment_id)
        .bind(self.hour)
        .bind(scope.organization_id)
        .bind(business_keys)
        .execute(&self.admin)
        .await
        .expect("insert business keys");
    }

    /// H, the journal cursor and the sampler cursor at the last event; the
    /// ledger history at the same row, aged past the 15 min rule.
    pub async fn process_all(&self) {
        let mut worker = Self::connect("worker_reader").await;
        self.process_all_on(&mut worker).await;
    }

    /// As `process_all`, on a `worker_reader` session that may already lead:
    /// once a worker's leader session holds (10601, 1), only it can process.
    pub async fn process_all_on(&self, worker: &mut PgConnection) {
        let (seq, rows) = (self.seq_at(None).await, self.events_total().await);
        let led: bool = sqlx::query_scalar("SELECT journal.processing_leader_try()")
            .fetch_one(&mut *worker)
            .await
            .expect("worker lock");
        assert!(
            led,
            "the worker key (10601, 1) is free or held by this session"
        );
        let advanced: bool = sqlx::query(ADVANCE_SQL)
            .bind(seq)
            .bind(rows)
            .fetch_one(&mut *worker)
            .await
            .expect("commit_processing")
            .get(0);
        assert!(advanced, "commit_processing did not advance H to seq {seq}");
        exec(&self.admin, "INSERT INTO journal.sampler_cursor (dataset_id, activation_id, epoch, txid, seq) SELECT m.dataset_id, m.activation_id, m.generation, c.txid, c.seq FROM journal.journal_meta AS m CROSS JOIN journal.journal_cursor AS c ON CONFLICT (singleton) DO UPDATE SET dataset_id = EXCLUDED.dataset_id, activation_id = EXCLUDED.activation_id, epoch = EXCLUDED.epoch, txid = EXCLUDED.txid, seq = EXCLUDED.seq").await;
        self.ledger_at(seq).await;
    }

    /// The only aged ledger history row of this epoch, at event `seq`.
    pub async fn ledger_at(&self, seq: i64) {
        exec(&self.admin, "DELETE FROM journal.ledger_position_history").await;
        sqlx::query("INSERT INTO journal.ledger_position_history (dataset_id, activation_id, epoch, txid, seq, at) SELECT m.dataset_id, m.activation_id, m.generation, e.txid, e.seq, clock_timestamp() - interval '16 minutes' FROM journal.journal_meta AS m CROSS JOIN journal.event AS e WHERE e.seq = $1")
            .bind(seq)
            .execute(&self.admin)
            .await
            .expect("ledger history");
    }

    /// A promote starts a new epoch: the old epoch's history is not a bound.
    pub async fn ledger_of_other_epoch(&self) {
        exec(
            &self.admin,
            "UPDATE journal.ledger_position_history SET epoch = epoch + 1",
        )
        .await;
    }

    pub async fn pause(&self) {
        exec(&self.admin, "UPDATE journal.journal_meta SET maint_paused_at = clock_timestamp(), maint_pause_reason = 'purge-live'").await;
    }

    /// Seq of the `nth` event of `scope` (1-based), or the last event overall.
    pub async fn seq_at(&self, nth: Option<(&Entity, i64)>) -> i64 {
        let row = match nth {
            Some((scope, n)) => sqlx::query("SELECT seq FROM journal.event WHERE project_id = $1 ORDER BY seq OFFSET $2 LIMIT 1")
                .bind(scope.project_id)
                .bind(n - 1)
                .fetch_one(&self.admin)
                .await,
            None => sqlx::query("SELECT max(seq) FROM journal.event").fetch_one(&self.admin).await,
        };
        row.expect("seq").get(0)
    }

    async fn events_total(&self) -> i64 {
        scalar(&self.admin, "SELECT count(*) FROM journal.event").await
    }

    /// Rows of `scope` in `table` (event by project, keys by environment).
    pub async fn rows(&self, table: &str, scope: &Entity) -> i64 {
        let sql = match table {
            "event" => "SELECT count(*) FROM journal.event WHERE project_id = $1",
            "dedup_event_key" => {
                "SELECT count(*) FROM journal.dedup_event_key WHERE environment_id = $2"
            }
            "dedup_business_key" => {
                "SELECT count(*) FROM journal.dedup_business_key WHERE environment_id = $2"
            }
            other => panic!("unknown table {other}"),
        };
        sqlx::query(sql)
            .bind(scope.project_id)
            .bind(scope.environment_id)
            .fetch_one(&self.admin)
            .await
            .expect("rows")
            .get(0)
    }

    /// `journal.key_stats` of the sampler for the fixture hour: (kind, org, keys).
    pub async fn key_stats(&self) -> Vec<(i16, Uuid, i64)> {
        let mut sampler = Self::connect("budget_sampler").await;
        let rows = sqlx::query("SELECT s.kind, s.organization_id, s.keys FROM journal.key_stats($1, $1 + interval '1 hour') AS s WHERE s.organization_id IS NOT NULL ORDER BY 1, 2")
            .bind(self.hour)
            .fetch_all(&mut sampler)
            .await
            .expect("key_stats as budget_sampler");
        rows.iter()
            .map(|row| (row.get(0), row.get(1), row.get(2)))
            .collect()
    }
}

/// One project with one environment, inside an organization.
pub struct Entity {
    pub organization_id: Uuid,
    pub project_id: Uuid,
    pub environment_id: Uuid,
}

impl Entity {
    pub fn new(organization_id: Uuid) -> Self {
        Self {
            organization_id,
            project_id: Uuid::new_v4(),
            environment_id: Uuid::new_v4(),
        }
    }
}

fn options(role: &str) -> PgConnectOptions {
    let host = std::env::var("METRILARK_PURGE_JOURNAL_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let port: u16 = std::env::var("METRILARK_PURGE_JOURNAL_PORT")
        .expect("METRILARK_PURGE_JOURNAL_PORT")
        .parse()
        .expect("port");
    let database = std::env::var("METRILARK_PURGE_JOURNAL_DATABASE")
        .expect("METRILARK_PURGE_JOURNAL_DATABASE");
    PgConnectOptions::new()
        .host(&host)
        .port(port)
        .username(role)
        .password("unused-trust")
        .database(&database)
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

// Same reset as the E7 fixture, limited to this clone's sessions.
const RESET_SQL: &str = "DO $reset$ DECLARE rel record; n bigint; BEGIN PERFORM pg_catalog.pg_terminate_backend(pid) FROM pg_catalog.pg_stat_activity WHERE datname = pg_catalog.current_database() AND pid <> pg_catalog.pg_backend_pid(); FOR rel IN SELECT n.nspname, c.relname, p.relname AS parent_name, h.inhdetachpending AS pending FROM pg_catalog.pg_inherits AS h JOIN pg_catalog.pg_class AS c ON c.oid = h.inhrelid JOIN pg_catalog.pg_namespace AS n ON n.oid = c.relnamespace JOIN pg_catalog.pg_class AS p ON p.oid = h.inhparent JOIN pg_catalog.pg_namespace AS pn ON pn.oid = p.relnamespace WHERE pn.nspname = 'journal' AND c.relkind = 'r' LOOP IF rel.pending THEN EXECUTE format('ALTER TABLE journal.%I DETACH PARTITION %I.%I FINALIZE', rel.parent_name, rel.nspname, rel.relname); END IF; EXECUTE format('DROP TABLE IF EXISTS %I.%I CASCADE', rel.nspname, rel.relname); END LOOP; FOR rel IN SELECT c.relname FROM pg_catalog.pg_class AS c JOIN pg_catalog.pg_namespace AS n ON n.oid = c.relnamespace WHERE n.nspname = 'journal_part' AND c.relkind = 'r' LOOP EXECUTE format('DROP TABLE IF EXISTS journal_part.%I CASCADE', rel.relname); END LOOP; EXECUTE (SELECT 'TRUNCATE ' || string_agg(format('%I.%I', n.nspname, c.relname), ', ') || ' RESTART IDENTITY CASCADE' FROM pg_catalog.pg_class AS c JOIN pg_catalog.pg_namespace AS n ON n.oid = c.relnamespace WHERE n.nspname = 'journal' AND c.relkind IN ('r', 'p')); IF NOT EXISTS (SELECT FROM pg_catalog.pg_constraint WHERE conname = 'generation_lineage_pkey') THEN ALTER TABLE journal.generation_lineage ADD CONSTRAINT generation_lineage_pkey PRIMARY KEY (child_activation_id); END IF; IF NOT EXISTS (SELECT FROM pg_catalog.pg_constraint WHERE conname = 'generation_lineage_activation_distinct_check') THEN ALTER TABLE journal.generation_lineage ADD CONSTRAINT generation_lineage_activation_distinct_check CHECK (child_activation_id <> parent_activation_id); END IF; IF NOT EXISTS (SELECT FROM pg_catalog.pg_constraint WHERE conname = 'generation_lineage_receipt_sha256_check') THEN ALTER TABLE journal.generation_lineage ADD CONSTRAINT generation_lineage_receipt_sha256_check CHECK (octet_length(receipt_sha256) = 32); END IF; FOR rel IN SELECT c.relname FROM pg_catalog.pg_class AS c JOIN pg_catalog.pg_namespace AS n ON n.oid = c.relnamespace WHERE n.nspname = 'journal' AND c.relkind = 'S' LOOP EXECUTE format('ALTER SEQUENCE journal.%I MINVALUE 1 MAXVALUE 1099511627776 START WITH 1 RESTART WITH 1 INCREMENT BY 1 CACHE 1 NO CYCLE', rel.relname); EXECUTE format('SELECT pg_catalog.setval(%L::regclass, 1, false)', 'journal.' || rel.relname); EXECUTE format('SELECT is_called::int FROM journal.%I', rel.relname) INTO n; IF n <> 0 THEN RAISE EXCEPTION 'reset: sequence % is_called', rel.relname; END IF; END LOOP; IF EXISTS (SELECT FROM pg_catalog.pg_inherits AS i JOIN pg_catalog.pg_class AS c ON c.oid = i.inhparent WHERE c.relnamespace = 'journal'::regnamespace) THEN RAISE EXCEPTION 'reset: partition or index inheritance remains'; END IF; FOR rel IN SELECT c.relname FROM pg_catalog.pg_class AS c WHERE c.relnamespace = 'journal'::regnamespace AND c.relkind IN ('r', 'p') LOOP EXECUTE format('SELECT count(*) FROM journal.%I', rel.relname) INTO n; IF n <> 0 THEN RAISE EXCEPTION 'reset: rows remain in %', rel.relname; END IF; END LOOP; END $reset$";

// The E7 fixture's commit_processing call: H to event `$1` over `$2` rows.
const ADVANCE_SQL: &str = "WITH meta AS (SELECT * FROM journal.journal_meta), high AS (SELECT * FROM journal.processing_highwater), cur AS (SELECT * FROM journal.journal_cursor), row AS (SELECT txid, seq, accepted_at FROM journal.event WHERE seq = $1), snap AS (SELECT pg_catalog.pg_snapshot_xmin(pg_catalog.pg_current_snapshot()) AS horizon), cycle AS (SELECT gen_random_uuid() AS id) SELECT journal.commit_processing((SELECT dataset_id FROM meta), (SELECT activation_id FROM meta), (SELECT generation FROM meta), (SELECT txid FROM cur), (SELECT seq FROM cur), (SELECT txid FROM row), (SELECT seq FROM row), (SELECT accepted_at FROM row), (SELECT accepted_at FROM row), (SELECT registry_seq FROM cur), (SELECT horizon FROM snap), (SELECT id FROM cycle), jsonb_build_object('version', 1, 'cycle_id', (SELECT id FROM cycle), 'from_seq', (SELECT exposure_seq FROM high), 'from_txid', (SELECT exposure_txid::text FROM high), 'min_accepted_at', (SELECT to_char(accepted_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') FROM row), 'mode', 'advancing', 'observed_h', (SELECT horizon::text FROM snap), 'previous_floor_p', (SELECT CASE WHEN qualified_floor_p IS NULL THEN NULL ELSE to_char(qualified_floor_p AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') END FROM high), 'reason', NULL, 'row_count', $2::bigint, 'source_activation_id', (SELECT activation_id FROM meta), 'source_dataset_id', (SELECT dataset_id FROM meta), 'source_epoch', (SELECT generation FROM meta), 'to_seq', (SELECT seq FROM row), 'to_txid', (SELECT txid::text FROM row)))";

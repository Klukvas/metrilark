//! Actual ingest_writer LOGIN: §12 allowlist positives and every forbidden path.
use crate::support::{
    admin, count_events, event_id, event_leaf, exec, ingest_connection, sqlstate,
};
use sqlx::{PgConnection, Row};

const COLUMNS: &str = "accepted_at, organization_id, project_id, environment_id, env_kind, source_class, bill_class, event_id, generation, analytic_date, tariff_rules_version, schema_version, cleaner_version, payload_format, batch_index, record_bytes, late, clock_skew, has_business_key, payload";

fn values(id: &str) -> String {
    format!(
        "clock_timestamp(), '70000000-0000-4000-8000-0000000000e3', '80000000-0000-4000-8000-0000000000e3', \
     '90000000-0000-4000-8000-0000000000e3', 1, 1, 1, '{id}', 1, (clock_timestamp() AT TIME ZONE 'UTC')::date, 1, 1, 1, 1, 0, 122, \
     false, false, false, '\\x7b7d'::bytea"
    )
}

async fn denied(connection: &mut PgConnection, sql: &str) {
    let error = exec(connection, sql).await.expect_err(sql);
    assert_eq!(sqlstate(&error), "42501", "{sql}: {error}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e3.py"]
async fn ingest_login_denies_every_forbidden_write_and_read() {
    let mut ingest = ingest_connection().await;
    let leaf = event_leaf();
    let id = event_id("deny");
    let mut forbidden = vec![
        // table-wide INSERT: txid and seq are not insertable; GENERATED ALWAYS is not the enforcement.
        format!(
            "INSERT INTO journal.event (txid, {COLUMNS}) VALUES (pg_current_xact_id(), {})",
            values(&id)
        ),
        format!(
            "INSERT INTO journal.event (seq, {COLUMNS}) OVERRIDING SYSTEM VALUE VALUES (101, {})",
            values(&id)
        ),
        format!(
            "INSERT INTO journal.\"{leaf}\" ({COLUMNS}) VALUES ({})",
            values(&id)
        ),
        "SELECT nextval('journal.event_seq')".into(),
        "SELECT setval('journal.event_seq', 101)".into(),
        "SELECT last_value FROM journal.event_seq".into(),
        "UPDATE journal.journal_meta SET maint_paused_at = now() WHERE false".into(),
        "UPDATE journal.dedup_event_key SET kid = kid WHERE false".into(),
        "DELETE FROM journal.dedup_business_key WHERE false".into(),
        "TRUNCATE journal.dedup_event_key".into(),
        "SELECT payload FROM journal.event LIMIT 0".into(),
        "SELECT * FROM journal.event LIMIT 0".into(),
        "SELECT txid, seq FROM journal.event LIMIT 0".into(),
        format!("SELECT * FROM journal.\"{leaf}\" LIMIT 0"),
        "SELECT * FROM journal.journal_cursor LIMIT 0".into(),
        "SELECT * FROM journal.processing_highwater LIMIT 0".into(),
        "SELECT journal.quota_usage_hourly(now() - interval '2 hours', now() - interval '1 hour')"
            .into(),
        "SELECT journal.bootstrap_dataset()".into(),
        "CREATE TABLE journal.e3_escape (x integer)".into(),
        "CREATE TEMP TABLE e3_escape (x integer)".into(),
    ];
    for role in [
        "journal_maint",
        "journal_owner",
        "pg_monitor",
        "pg_read_all_data",
        "pg_write_all_data",
        "worker_reader",
    ] {
        forbidden.push(format!("SET ROLE {role}"));
    }
    for sql in &forbidden {
        denied(&mut ingest, sql).await;
    }
    // COPY with seq into the parent and COPY into a leaf are refused before data flows.
    for copy in [
        format!("COPY journal.event (seq, {COLUMNS}) FROM STDIN"),
        format!("COPY journal.\"{leaf}\" ({COLUMNS}) FROM STDIN"),
    ] {
        match ingest.copy_in_raw(copy.as_str()).await {
            Ok(_) => panic!("COPY accepted: {copy}"),
            Err(error) => assert_eq!(sqlstate(&error), "42501", "{copy}: {error}"),
        }
    }
    let memberships: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_auth_members WHERE member = 'ingest_writer'::regrole",
    )
    .fetch_one(&mut ingest)
    .await
    .expect("memberships");
    assert_eq!(memberships, 0, "no owner/service membership");
    let table_insert: bool =
        sqlx::query_scalar("SELECT has_table_privilege('journal.event', 'INSERT')")
            .fetch_one(&mut ingest)
            .await
            .expect("privilege");
    assert!(!table_insert, "only column-level INSERT on journal.event");
    assert_eq!(
        count_events(&admin().await, &id).await,
        0,
        "every denial left no row"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e3.py"]
async fn ingest_login_column_insert_without_seq_txid() {
    let mut ingest = ingest_connection().await;
    let id = event_id("column");
    let session: String = sqlx::query_scalar("SELECT session_user::text")
        .fetch_one(&mut ingest)
        .await
        .expect("session");
    assert_eq!(session, "ingest_writer");
    exec(
        &mut ingest,
        &format!(
            "INSERT INTO journal.event ({COLUMNS}) VALUES ({})",
            values(&id)
        ),
    )
    .await
    .expect("column INSERT");
    exec(&mut ingest, "SELECT * FROM journal.dedup_event_key LIMIT 0")
        .await
        .expect("SELECT keys");
    exec(
        &mut ingest,
        "SELECT * FROM journal.dedup_business_key LIMIT 0",
    )
    .await
    .expect("SELECT business keys");
    exec(
        &mut ingest,
        "SELECT dataset_id, epoch, phase FROM journal.journal_meta",
    )
    .await
    .expect("SELECT meta");
    exec(&mut ingest, "SELECT * FROM journal.budget_snapshot LIMIT 0")
        .await
        .expect("SELECT budget snapshot");
    let row = sqlx::query("SELECT seq, txid::text, record_bytes, payload_format FROM journal.event WHERE event_id = $1")
        .bind(&id)
        .fetch_one(&admin().await)
        .await
        .expect("row");
    let seq: i64 = row.get(0);
    assert!(
        (1..=1_099_511_627_776).contains(&seq),
        "seq from IDENTITY R(1): {seq}"
    );
    assert!(!row.get::<String, _>(1).is_empty(), "txid from DEFAULT");
    assert_eq!((row.get::<i32, _>(2), row.get::<i16, _>(3)), (122, 1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e3.py"]
async fn ingest_session_settings_and_other_roles_local() {
    let mut ingest = ingest_connection().await;
    for (name, expected) in [
        ("synchronous_commit", "on"),
        ("statement_timeout", "0"),
        ("transaction_timeout", "8s"),
        ("lock_timeout", "2s"),
        ("idle_in_transaction_session_timeout", "5s"),
        ("plan_cache_mode", "force_custom_plan"),
        ("TimeZone", "UTC"),
        ("jit", "off"),
        ("search_path", "pg_catalog, journal, pg_temp"),
        ("log_statement", "none"),
        ("log_parameter_max_length", "0"),
        ("transaction_isolation", "read committed"),
    ] {
        let value: String = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT current_setting('{name}')"
        )))
        .fetch_one(&mut ingest)
        .await
        .expect(name);
        assert_eq!(value, expected, "ingest_writer {name}");
    }
    // Product LOGIN roles since S4/S5/S6: connect as-is. Do not fold them into
    // the temporary LOGIN→NOLOGIN probe below — that restore would leave the
    // shared E3/E4 cluster without journal_maint LOGIN (E4 reaper needs it).
    for role in [
        "journal_guard",
        "journal_maint",
        "budget_sampler",
        "journal_operator",
    ] {
        let url = crate::support::env("METRILARK_E3_INGEST_URL").replacen("ingest_writer", role, 1);
        let mut session = <PgConnection as sqlx::Connection>::connect(&url)
            .await
            .unwrap_or_else(|error| panic!("{role} LOGIN: {error}"));
        let commit: String = sqlx::query_scalar("SELECT current_setting('synchronous_commit')")
            .fetch_one(&mut session)
            .await
            .unwrap_or_else(|error| panic!("{role} synchronous_commit: {error}"));
        assert_eq!(commit, "local", "{role} synchronous_commit");
    }
    // Remaining journal roles stay NOLOGIN in 2-01: LOGIN only for this probe,
    // then restore so the shared E3/E4 fixture keeps the product attribute.
    let admin = admin().await;
    let database: String = sqlx::query_scalar("SELECT current_database()::text")
        .fetch_one(&admin)
        .await
        .expect("database");
    let roles = [
        "worker_reader",
        "ledger_journal",
        "journal_owner",
        "monitor",
        "replicator",
        "failover",
    ];
    let mut observed = Vec::new();
    for role in roles {
        exec(
            &admin,
            &format!("ALTER ROLE {role} LOGIN; GRANT CONNECT ON DATABASE \"{database}\" TO {role}"),
        )
        .await
        .expect("temporary LOGIN");
        let url = crate::support::env("METRILARK_E3_INGEST_URL").replacen("ingest_writer", role, 1);
        let value = match <PgConnection as sqlx::Connection>::connect(&url).await {
            Ok(mut session) => {
                sqlx::query_scalar::<_, String>("SELECT current_setting('synchronous_commit')")
                    .fetch_one(&mut session)
                    .await
                    .ok()
            }
            Err(_) => None,
        };
        exec(
            &admin,
            &format!(
                "REVOKE CONNECT ON DATABASE \"{database}\" FROM {role}; ALTER ROLE {role} NOLOGIN"
            ),
        )
        .await
        .expect("restore NOLOGIN");
        observed.push((role, value));
    }
    let logins: i64 =
        sqlx::query_scalar("SELECT count(*) FROM pg_roles WHERE rolcanlogin AND rolname = ANY($1)")
            .bind(roles.to_vec())
            .fetch_one(&admin)
            .await
            .expect("logins");
    assert_eq!(logins, 0, "temporary LOGIN restored");
    for (role, value) in observed {
        assert_eq!(
            value.as_deref(),
            Some("local"),
            "{role} synchronous_commit in an actual session"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e3.py"]
async fn lock_keys_refuses_non_read_committed_and_invalid_input() {
    let mut ingest = ingest_connection().await;
    for (prefix, call, state) in [
        (
            "BEGIN ISOLATION LEVEL REPEATABLE READ",
            "SELECT journal.lock_keys(ARRAY[1]::bigint[])",
            "25000",
        ),
        (
            "BEGIN ISOLATION LEVEL SERIALIZABLE",
            "SELECT journal.lock_keys(ARRAY[1]::bigint[])",
            "25000",
        ),
        (
            "BEGIN",
            "SELECT journal.lock_keys(ARRAY[]::bigint[])",
            "22023",
        ),
        (
            "BEGIN",
            "SELECT journal.lock_keys(ARRAY[1, NULL]::bigint[])",
            "22023",
        ),
        ("BEGIN", "SELECT journal.lock_keys(NULL)", "22023"),
        (
            "BEGIN",
            "SELECT journal.lock_keys(ARRAY[[1, 2], [3, 4]]::bigint[])",
            "22023",
        ),
        (
            "BEGIN",
            "SELECT journal.lock_keys(ARRAY(SELECT generate_series(1, 301))::bigint[])",
            "22023",
        ),
    ] {
        exec(&mut ingest, prefix).await.expect("begin");
        let error = exec(&mut ingest, call).await.expect_err(call);
        assert_eq!(sqlstate(&error), state, "{prefix}; {call}");
        exec(&mut ingest, "ROLLBACK").await.expect("rollback");
    }
    // A write before lock_keys is refused: the locks must precede every write.
    exec(&mut ingest, "BEGIN").await.expect("begin");
    exec(
        &mut ingest,
        &format!(
            "INSERT INTO journal.event ({COLUMNS}) VALUES ({})",
            values(&event_id("first"))
        ),
    )
    .await
    .expect("insert");
    let error = exec(&mut ingest, "SELECT journal.lock_keys(ARRAY[1]::bigint[])")
        .await
        .expect_err("write before locks");
    assert_eq!(sqlstate(&error), "25000");
    exec(&mut ingest, "ROLLBACK").await.expect("rollback");
    exec(&mut ingest, "BEGIN").await.expect("begin");
    let row = sqlx::query("SELECT journal.lock_keys(ARRAY(SELECT generate_series(-150, 149))::bigint[]) <= clock_timestamp()")
        .fetch_one(&mut ingest)
        .await
        .expect("300 keys");
    assert!(row.get::<bool, _>(0));
    let held: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND pid = pg_backend_pid() AND granted")
        .fetch_one(&mut ingest)
        .await
        .expect("locks");
    assert_eq!(held, 300, "one transaction advisory lock per distinct hash");
    exec(&mut ingest, "ROLLBACK").await.expect("rollback");
}

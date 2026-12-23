//! Actual LOGIN sessions: journal_maint has exactly the readback EXECUTE and
//! leaf DDL in journal_part; ingest_writer reaches leaves only via the parent.
use crate::support::*;
use metrilark_ingestion::journal_lifecycle::{LifecycleTimings, floor_hour};
use sqlx::Row;

async fn denied(pool: &sqlx::PgPool, sql: &str) {
    let error = sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(pool)
        .await
        .expect_err(sql);
    let code = error
        .as_database_error()
        .and_then(|e| e.code())
        .map(|c| c.into_owned());
    assert_eq!(code.as_deref(), Some("42501"), "{sql}: {error}");
}

#[tokio::test]
#[ignore]
async fn maint_login_has_exactly_readback_execute_and_leaf_ddl() {
    let maint = maint().await;
    for sql in [
        "INSERT INTO journal.readback_phase SELECT * FROM journal.readback_phase WHERE false",
        "UPDATE journal.readback_manifest SET inventory_count = inventory_count WHERE false",
        "DELETE FROM journal.readback_inventory WHERE false",
        "TRUNCATE journal.readback_phase",
        "SELECT count(*) FROM journal.readback_inventory",
        "SELECT pg_stat_file('PG_VERSION', true)",
        "SELECT pg_read_file('PG_VERSION')",
        "SELECT journal.readback_reader_state(now(), 'SELECT')",
        "CREATE TABLE journal.e5_probe (a integer)",
        "CREATE TEMP TABLE e5_probe (a integer)",
        "CREATE FUNCTION journal_part.e5_probe() RETURNS integer LANGUAGE sql AS 'SELECT 1'",
        "CREATE FUNCTION journal_part.e5_probe_pl() RETURNS integer LANGUAGE plpgsql AS 'BEGIN RETURN 1; END'",
        "SET ROLE journal_owner",
    ] {
        denied(&maint, sql).await;
    }
    // Leaf DDL in journal_part only.
    sqlx::raw_sql(
        "CREATE TABLE journal_part.e5_probe (a integer); DROP TABLE journal_part.e5_probe",
    )
    .execute(&maint)
    .await
    .expect("leaf DDL");
    // The witness takes an operation, never a path.
    let error = sqlx::query("SELECT * FROM journal.readback_sql_witness($1)")
        .bind(uuid::Uuid::from_u128(0xe5))
        .fetch_all(&maint)
        .await
        .expect_err("unknown op");
    assert_eq!(
        error.as_database_error().and_then(|e| e.code()).as_deref(),
        Some("MR009")
    );
    let row = sqlx::query("SELECT session_user::text, current_setting('statement_timeout'), current_setting('lock_timeout'), current_setting('synchronous_commit')")
        .fetch_one(&maint)
        .await
        .expect("session");
    let settings: (String, String, String, String) =
        (row.get(0), row.get(1), row.get(2), row.get(3));
    assert_eq!(
        settings,
        (
            "journal_maint".into(),
            "5s".into(),
            "1s".into(),
            "local".into()
        )
    );
}

#[tokio::test]
#[ignore]
async fn ingest_writer_reaches_journal_part_leaves_only_through_the_parent() {
    let admin = admin().await;
    let maint = maint().await;
    let (mut lifecycle, _) = lifecycle(LifecycleTimings::PRODUCTION).await;
    let catalog = lifecycle.discover().await.expect("discover");
    lifecycle
        .precreate(now(&admin).await, &catalog, usize::MAX)
        .await
        .expect("precreate");
    let hour = floor_hour(now(&admin).await);
    create_leaf(&maint, "dedup_event_key", hour).await;
    let ingest = pool("METRILARK_E5_INGEST_URL", 1).await;
    sqlx::query("INSERT INTO journal.dedup_event_key (environment_id, source_class, event_id, accepted_at, organization_id, fp_tag, kid, fp_v, cleaner_version) \
                 VALUES (gen_random_uuid(), 1, 'e5-ingest-parent-01', clock_timestamp(), gen_random_uuid(), '\\x00112233445566778899aabbccddeeff', 1, 1, 1)")
        .execute(&ingest)
        .await
        .expect("INSERT through the parent into a journal_part leaf");
    let found: i64 = sqlx::query("SELECT count(*) FROM journal.dedup_event_key WHERE event_id = 'e5-ingest-parent-01' AND accepted_at >= $1 AND accepted_at < $1 + interval '1 hour'")
        .bind(hour)
        .fetch_one(&ingest)
        .await
        .expect("SELECT through the parent")
        .get(0);
    assert_eq!(found, 1);
    let usage: bool = sqlx::query("SELECT has_schema_privilege('journal_part', 'USAGE')")
        .fetch_one(&ingest)
        .await
        .expect("usage")
        .get(0);
    assert!(!usage, "ingest_writer has no USAGE on journal_part");
    let leaf = format!("journal_part.dedup_event_key_p{}", hour.format("%Y%m%d%H"));
    denied(&ingest, &format!("SELECT count(*) FROM {leaf}")).await;
    denied(
        &ingest,
        &format!("INSERT INTO {leaf} SELECT * FROM {leaf} WHERE false"),
    )
    .await;
}

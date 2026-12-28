//! Forward-only ClickHouse schema deployment with version + checksum ledger.
//!
//! Placed in `metrilark-storage` next to the ClickHouse client and the control-plane
//! migration runner: the same crate already owns CH connectivity (ADR-0009 boundary)
//! and the `metrilark migrate*` CLI facade. Processing owns retention jobs, not DDL.
//!
//! A ClickHouse restore builds the schema of a copy from these scripts, never
//! from the copy's own DDL (ADR-0006 §10 step 2, 4-07 S1): `migrate_clickhouse_to`
//! stops at the copy's version, `clickhouse-backup restore --data` attaches the
//! parts, then `migrate_clickhouse` brings the schema to this binary's head.

use clickhouse::Client;
use clickhouse::Row;
use metrilark_core::config::ClickHouseSettings;
use metrilark_core::secret::SecretError;
use secrecy::ExposeSecret;
use serde::Deserialize;
use sha2::{Digest, Sha384};

/// Stable codes only; never echo SQL, passwords, or server messages.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{code}")]
pub struct ClickHouseMigrationError {
    pub code: &'static str,
    pub version: Option<u64>,
}

impl ClickHouseMigrationError {
    fn new(code: &'static str, version: Option<u64>) -> Self {
        Self { code, version }
    }
}

#[derive(Debug)]
struct Migration {
    version: u64,
    name: &'static str,
    sql: &'static str,
}

/// Embedded numbered scripts under `migrations/clickhouse/`.
fn migrations() -> Vec<Migration> {
    const FILES: &[(&str, &str)] = &[
        (
            "0001_analytics_tables",
            include_str!("../../../migrations/clickhouse/0001_analytics_tables.sql"),
        ),
        (
            "0002_build_tmp",
            include_str!("../../../migrations/clickhouse/0002_build_tmp.sql"),
        ),
        (
            "0003_quarantine_journal_fields",
            include_str!("../../../migrations/clickhouse/0003_quarantine_journal_fields.sql"),
        ),
        (
            "0004_agg_dim_pageview_visitor_days",
            include_str!("../../../migrations/clickhouse/0004_agg_dim_pageview_visitor_days.sql"),
        ),
        (
            "0005_staging_raw_floor",
            include_str!("../../../migrations/clickhouse/0005_staging_raw_floor.sql"),
        ),
        (
            "0006_engagement",
            include_str!("../../../migrations/clickhouse/0006_engagement.sql"),
        ),
    ];
    FILES
        .iter()
        .map(|(name, sql)| {
            let version: u64 = name
                .split('_')
                .next()
                .and_then(|v| v.parse().ok())
                .expect("migration file must start with a numeric version");
            Migration { version, name, sql }
        })
        .collect()
}

/// The newest embedded migration: the schema version this binary deploys.
pub fn head_version() -> u64 {
    migrations().last().map_or(0, |migration| migration.version)
}

fn checksum(sql: &str) -> String {
    let digest = Sha384::digest(sql.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Split a migration file into executable statements (`;` terminators).
fn statements(sql: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut buf = String::new();
    for line in sql.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("--") && buf.trim().is_empty() {
            continue;
        }
        buf.push_str(line);
        buf.push('\n');
        if trimmed.ends_with(';') {
            let statement = buf.trim().trim_end_matches(';').trim().to_owned();
            buf.clear();
            if !statement.is_empty() {
                out.push(statement);
            }
        }
    }
    let tail = buf.trim().trim_end_matches(';').trim();
    if !tail.is_empty() {
        out.push(tail.to_owned());
    }
    out
}

#[derive(Debug, Clone, Row, Deserialize)]
struct AppliedRow {
    version: u64,
    checksum: String,
}

const CREATE_DATABASE: &str = "CREATE DATABASE IF NOT EXISTS {db:Identifier}";

// Timezone is schema, not a request value.
const CREATE_LEDGER: &str = "CREATE TABLE IF NOT EXISTS _metrilark_ch_migrations (
              version UInt64,
              name String,
              checksum String,
              applied_at DateTime64(3, 'UTC'),
              success UInt8
            ) ENGINE = ReplacingMergeTree(applied_at)
            ORDER BY version"; // ch-lint: allow-literal UTC timezone in DDL type

const SELECT_APPLIED: &str = "SELECT version, checksum
             FROM _metrilark_ch_migrations FINAL
             WHERE success = 1
             ORDER BY version";

const INSERT_APPLIED: &str =
    "INSERT INTO _metrilark_ch_migrations (version, name, checksum, applied_at, success)
             VALUES ({version:UInt64}, {name:String}, {checksum:String}, now64(3), 1)";

async fn ensure_database_and_ledger(
    client: &Client,
    database: &str,
) -> Result<(), ClickHouseMigrationError> {
    // With CLICKHOUSE_SKIP_USER_SETUP the image may not create CLICKHOUSE_DB.
    if !database
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err(ClickHouseMigrationError::new(
            "clickhouse_migration_configuration_invalid",
            None,
        ));
    }
    // ClickHouse refuses every query of a session whose database does not exist,
    // this one too: it runs from the server's own `default`.
    client
        .clone()
        .with_database("default")
        .query(CREATE_DATABASE)
        .param("db", database)
        .execute()
        .await
        .map_err(|_| ClickHouseMigrationError::new("clickhouse_migration_execute_failed", None))?;
    client
        .query(CREATE_LEDGER)
        .execute()
        .await
        .map_err(|_| ClickHouseMigrationError::new("clickhouse_migration_execute_failed", None))
}

async fn applied_map(
    client: &Client,
) -> Result<std::collections::HashMap<u64, String>, ClickHouseMigrationError> {
    let rows = client
        .query(SELECT_APPLIED)
        .fetch_all::<AppliedRow>()
        .await
        .map_err(|_| ClickHouseMigrationError::new("clickhouse_migration_execute_failed", None))?;
    Ok(rows
        .into_iter()
        .map(|row| (row.version, row.checksum))
        .collect())
}

/// The embedded migrations to apply, in order. With `target` (a copy's version)
/// the database must not already be past it, and a version this binary does
/// not have refuses before anything runs: a copy newer than the binary is a STOP.
fn pending<'a>(
    all: &'a [Migration],
    applied: &std::collections::HashMap<u64, String>,
    target: Option<u64>,
) -> Result<Vec<&'a Migration>, ClickHouseMigrationError> {
    if let Some(version) = target {
        check_target(all, version)?;
        if applied
            .keys()
            .any(|applied_version| *applied_version > version)
        {
            return Err(ClickHouseMigrationError::new(
                "clickhouse_migration_target_behind",
                Some(version),
            ));
        }
    }
    let mut out = Vec::new();
    for migration in all
        .iter()
        .filter(|migration| target.is_none_or(|version| migration.version <= version))
    {
        match applied.get(&migration.version) {
            Some(existing) if existing == &checksum(migration.sql) => {}
            Some(_) => {
                return Err(ClickHouseMigrationError::new(
                    "clickhouse_migration_checksum_mismatch",
                    Some(migration.version),
                ));
            }
            None => out.push(migration),
        }
    }
    Ok(out)
}

fn check_target(all: &[Migration], version: u64) -> Result<(), ClickHouseMigrationError> {
    let head = all.last().map_or(0, |migration| migration.version);
    if version > head {
        return Err(ClickHouseMigrationError::new(
            "clickhouse_migration_target_ahead",
            Some(version),
        ));
    }
    if !all.iter().any(|migration| migration.version == version) {
        return Err(ClickHouseMigrationError::new(
            "clickhouse_migration_target_invalid",
            Some(version),
        ));
    }
    Ok(())
}

async fn apply_one(client: &Client, migration: &Migration) -> Result<(), ClickHouseMigrationError> {
    let sum = checksum(migration.sql);
    for statement in statements(migration.sql) {
        crate::analytics_schema_apply::execute_embedded(client, &statement)
            .await
            .map_err(|_| {
                ClickHouseMigrationError::new(
                    "clickhouse_migration_execute_failed",
                    Some(migration.version),
                )
            })?;
    }
    client
        .query(INSERT_APPLIED)
        .param("version", migration.version)
        .param("name", migration.name)
        .param("checksum", sum.as_str())
        .execute()
        .await
        .map_err(|_| {
            ClickHouseMigrationError::new(
                "clickhouse_migration_execute_failed",
                Some(migration.version),
            )
        })?;
    Ok(())
}

/// Applies pending ClickHouse migrations. Service startup never calls this.
pub async fn migrate_clickhouse(
    settings: &ClickHouseSettings,
) -> Result<(), ClickHouseMigrationError> {
    run(settings, None).await
}

/// Applies the embedded migrations up to and including `version`, the schema
/// version recorded with a backup copy. Refuses a version newer than this
/// binary and a database already past it, before any DDL.
pub async fn migrate_clickhouse_to(
    settings: &ClickHouseSettings,
    version: u64,
) -> Result<(), ClickHouseMigrationError> {
    run(settings, Some(version)).await
}

async fn run(
    settings: &ClickHouseSettings,
    target: Option<u64>,
) -> Result<(), ClickHouseMigrationError> {
    let result: Result<(), ClickHouseMigrationError> = async {
        let all = migrations();
        if let Some(version) = target {
            check_target(&all, version)?;
        }
        let client = super::clickhouse::client(settings).map_err(|_: SecretError| {
            ClickHouseMigrationError::new("clickhouse_migration_credentials_invalid", None)
        })?;
        // Fail closed on empty/ambiguous secrets before DDL.
        let _ = settings.password().map_err(|_| {
            ClickHouseMigrationError::new("clickhouse_migration_credentials_invalid", None)
        })?;
        let _ = settings.url.expose_secret();

        ensure_database_and_ledger(&client, &settings.database).await?;
        let applied = applied_map(&client).await?;
        for migration in pending(&all, &applied, target)? {
            apply_one(&client, migration).await?;
        }
        Ok(())
    }
    .await;
    if let Err(error) = &result {
        tracing::error!(
            code = error.code,
            version = error.version,
            "clickhouse migration failed"
        );
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statements_skip_leading_comments_and_split_on_semicolon() {
        let sql = "-- header\nCREATE TABLE a (x UInt8);\n-- mid\nCREATE TABLE b (y UInt8);\n";
        assert_eq!(
            statements(sql),
            vec![
                "CREATE TABLE a (x UInt8)".to_owned(),
                "CREATE TABLE b (y UInt8)".to_owned(),
            ]
        );
    }

    #[test]
    fn checksum_is_stable_sha384_hex() {
        let sum = checksum("SELECT 1;\n");
        assert_eq!(sum.len(), 96);
        assert!(sum.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(sum, checksum("SELECT 1;\n"));
    }

    fn applied(versions: &[u64]) -> std::collections::HashMap<u64, String> {
        let all = migrations();
        versions
            .iter()
            .map(|version| {
                let migration = all
                    .iter()
                    .find(|migration| migration.version == *version)
                    .expect("embedded version");
                (*version, checksum(migration.sql))
            })
            .collect()
    }

    fn versions(list: &[&Migration]) -> Vec<u64> {
        list.iter().map(|migration| migration.version).collect()
    }

    #[test]
    fn head_applies_everything_missing() {
        let all = migrations();
        let plan = pending(&all, &applied(&[1, 2]), None).expect("plan");
        assert_eq!(versions(&plan), vec![3, 4, 5, 6]);
        assert_eq!(head_version(), 6);
    }

    #[test]
    fn target_stops_at_the_copy_version_then_head_continues() {
        let all = migrations();
        let to_three = pending(&all, &applied(&[]), Some(3)).expect("plan");
        assert_eq!(versions(&to_three), vec![1, 2, 3]);
        let forward = pending(&all, &applied(&[1, 2, 3]), None).expect("plan");
        assert_eq!(versions(&forward), vec![4, 5, 6]);
        let again = pending(&all, &applied(&[1, 2, 3]), Some(3)).expect("plan");
        assert!(again.is_empty());
    }

    #[test]
    fn a_copy_newer_than_the_binary_stops() {
        let all = migrations();
        let error = pending(&all, &applied(&[]), Some(head_version() + 1)).expect_err("ahead");
        assert_eq!(error.code, "clickhouse_migration_target_ahead");
        assert_eq!(error.version, Some(head_version() + 1));
    }

    #[test]
    fn a_database_past_the_target_or_an_unknown_target_refuses() {
        let all = migrations();
        let behind = pending(&all, &applied(&[1, 2, 3, 4]), Some(3)).expect_err("behind");
        assert_eq!(behind.code, "clickhouse_migration_target_behind");
        let zero = pending(&all, &applied(&[]), Some(0)).expect_err("zero");
        assert_eq!(zero.code, "clickhouse_migration_target_invalid");
    }

    #[test]
    fn a_changed_script_below_the_target_is_a_checksum_mismatch() {
        let all = migrations();
        let mut changed = applied(&[1]);
        changed.insert(1, "0".repeat(96));
        let error = pending(&all, &changed, Some(2)).expect_err("mismatch");
        assert_eq!(error.code, "clickhouse_migration_checksum_mismatch");
        assert_eq!(error.version, Some(1));
    }

    #[test]
    fn embedded_migrations_are_ordered_and_named() {
        let list = migrations();
        assert_eq!(list.len(), 6);
        assert_eq!(list[0].version, 1);
        assert_eq!(list[0].name, "0001_analytics_tables");
        assert_eq!(list[1].version, 2);
        assert_eq!(list[2].version, 3);
        assert_eq!(list[2].name, "0003_quarantine_journal_fields");
        assert_eq!(list[3].version, 4);
        assert_eq!(list[3].name, "0004_agg_dim_pageview_visitor_days");
        assert!(list[3].sql.contains("pageview_visitor_days"));
        assert_eq!(list[4].version, 5);
        assert_eq!(list[4].name, "0005_staging_raw_floor");
        assert!(
            list[4]
                .sql
                .contains("CREATE TABLE IF NOT EXISTS staging_raw_floor")
        );
        assert_eq!(list[5].version, 6);
        assert_eq!(list[5].name, "0006_engagement");
        assert!(list[0].sql.contains("events_raw"));
        assert!(list[0].sql.contains("ingest_checkpoint"));
        assert!(list[0].sql.contains("bootstrap_bottom"));
        assert!(list[1].sql.contains("build_tmp"));
    }

    /// The previous worker keeps inserting after 0006 and may be rolled back
    /// to: every statement only adds a column that has a default.
    #[test]
    fn engagement_only_adds_columns_with_defaults() {
        let list = migrations();
        let sql: String = list[5]
            .sql
            .lines()
            .filter(|line| !line.trim_start().starts_with("--"))
            .collect::<Vec<_>>()
            .join("\n");
        let statements: Vec<&str> = sql
            .split(';')
            .map(str::trim)
            .filter(|statement| !statement.is_empty())
            .collect();
        assert_eq!(statements.len(), 3);
        for statement in statements {
            let (head, clauses) = statement.split_once('\n').expect("clauses");
            assert!(head.starts_with("ALTER TABLE "), "{head}");
            for clause in clauses.split(',').map(str::trim) {
                assert!(clause.starts_with("ADD COLUMN IF NOT EXISTS "), "{clause}");
                assert!(clause.contains(" DEFAULT "), "{clause}");
            }
        }
    }
}

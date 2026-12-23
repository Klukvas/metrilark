//! A private copy of the migrated control-plane template.
//!
//! Same template, setup lock and role bookkeeping as the salt rotator,
//! retention and builder fixtures: roles are cluster-wide, so every crate that
//! needs a migrated control plane shares one template under one lock and the
//! last copy to leave drops it with the roles it created.

use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool};
use std::collections::BTreeSet;
use std::path::Path;

const TEMPLATE: &str = "metrilark_salt_rotator_template";
const BUILDING: &str = "metrilark_salt_rotator_building";
const COPY_PREFIX: &str = "salt_rotator_";
const SETUP_LOCK: i64 = 2_020_527;

pub struct Database {
    pub admin: PgPool,
    _copy: Copy,
}

struct Copy(String);

impl Database {
    pub async fn new() -> Self {
        let mut setup = locked()
            .await
            .expect("PostgreSQL superuser from METRILARK__CONTROL_DB__*");
        ensure_template(&mut setup).await;
        let database = unique_database_name();
        execute(
            &mut setup,
            format!("CREATE DATABASE {database} TEMPLATE {TEMPLATE}"),
        )
        .await
        .expect("copy the template");
        setup.close().await.expect("close setup session");
        let admin = PgPoolOptions::new()
            // Race cases hold two transactions while a third watches locks.
            .max_connections(4)
            .connect_with(superuser(Some(&database)))
            .await
            .expect("superuser in the test database");
        Self {
            admin,
            _copy: Copy(database),
        }
    }
}

/// Gives a role of the template the superuser's password, so a test logs in
/// as that role for real. Roles are cluster-wide: the same `ALTER ROLE` from
/// two test processes at once fails with "tuple concurrently updated", and an
/// advisory lock in the test's own copy does not exclude the other copies, so
/// the change runs under the setup lock on the shared superuser database.
#[allow(dead_code)]
pub async fn set_login_password(role: &str) {
    let password = variable("PASSWORD").expect("METRILARK__CONTROL_DB__PASSWORD");
    set_role_password(role, &password).await;
}

/// The same change with a password of the test's own, under the same lock.
#[allow(dead_code)]
pub async fn set_role_password(role: &str, password: &str) {
    let mut setup = locked()
        .await
        .expect("PostgreSQL superuser from METRILARK__CONTROL_DB__*");
    let sql: String =
        sqlx::query_scalar("SELECT format('ALTER ROLE %I PASSWORD %L', $1::text, $2::text)")
            .bind(role)
            .bind(password)
            .fetch_one(&mut setup)
            .await
            .expect("quote the login password");
    execute(&mut setup, sql).await.expect("login password");
    setup.close().await.expect("close setup session");
}

impl Drop for Copy {
    fn drop(&mut self) {
        let database = std::mem::take(&mut self.0);
        let cleanup = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map(|runtime| runtime.block_on(leave(&database)))
        });
        match cleanup.join() {
            Ok(Ok(Ok(()))) => {}
            failure => eprintln!("billing schema fixture: cleanup failed: {failure:?}"),
        }
    }
}

fn variable(key: &str) -> Option<String> {
    std::env::var(format!("METRILARK__CONTROL_DB__{key}")).ok()
}

fn superuser(database: Option<&str>) -> PgConnectOptions {
    let fallback = variable("DATABASE").unwrap_or_else(|| "metrilark".to_owned());
    PgConnectOptions::new()
        .host(&variable("HOST").unwrap_or_else(|| "127.0.0.1".to_owned()))
        .port(variable("PORT").map_or(5432, |port| {
            port.parse().expect("METRILARK__CONTROL_DB__PORT")
        }))
        .username(&variable("USER").unwrap_or_else(|| "metrilark".to_owned()))
        .password(&variable("PASSWORD").expect("METRILARK__CONTROL_DB__PASSWORD"))
        .database(database.unwrap_or(&fallback))
}

async fn locked() -> Result<PgConnection, sqlx::Error> {
    let mut setup = PgConnection::connect_with(&superuser(None)).await?;
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(SETUP_LOCK)
        .execute(&mut setup)
        .await?;
    Ok(setup)
}

async fn execute(connection: &mut PgConnection, sql: String) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(AssertSqlSafe(sql))
        .execute(connection)
        .await
        .map(|_| ())
}

async fn database_exists(connection: &mut PgConnection, name: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)")
        .bind(name)
        .fetch_one(connection)
        .await
}

async fn roles(connection: &mut PgConnection) -> Result<BTreeSet<String>, sqlx::Error> {
    let names: Vec<String> =
        sqlx::query_scalar("SELECT rolname::text FROM pg_roles WHERE rolname !~ '^pg_'")
            .fetch_all(connection)
            .await?;
    Ok(names.into_iter().collect())
}

fn plain(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

async fn drop_roles(
    connection: &mut PgConnection,
    names: impl IntoIterator<Item = String>,
) -> Result<(), sqlx::Error> {
    for name in names.into_iter().filter(|name| plain(name)) {
        execute(connection, format!("DROP ROLE IF EXISTS {name}")).await?;
    }
    Ok(())
}

async fn ensure_template(setup: &mut PgConnection) {
    if database_exists(setup, TEMPLATE).await.expect("catalog") {
        return;
    }
    assert!(
        !database_exists(setup, BUILDING).await.expect("catalog"),
        "{BUILDING} left from a dead build; recreate the cluster"
    );
    let before = roles(setup).await.expect("catalog");
    assert!(
        !before.contains("cp_api"),
        "cluster has CP roles but not {TEMPLATE}; need a fresh integration cluster"
    );
    if let Err(error) = build(setup, &before).await {
        let created = roles(setup).await.unwrap_or_default();
        let _ = execute(
            setup,
            format!("DROP DATABASE IF EXISTS {BUILDING} WITH (FORCE)"),
        )
        .await;
        let _ = drop_roles(setup, created.difference(&before).cloned()).await;
        panic!("building {TEMPLATE}: {error}");
    }
}

async fn build(setup: &mut PgConnection, before: &BTreeSet<String>) -> Result<(), sqlx::Error> {
    execute(setup, format!("CREATE DATABASE {BUILDING}")).await?;
    let mut building = PgConnection::connect_with(&superuser(Some(BUILDING))).await?;
    for sql in migrations() {
        execute(&mut building, format!("BEGIN;\n{sql}\nCOMMIT;")).await?;
    }
    let created = roles(&mut building).await?;
    let listed: Vec<&str> = created
        .difference(before)
        .map(String::as_str)
        .filter(|name| plain(name))
        .collect();
    let comment = format!("COMMENT ON DATABASE {BUILDING} IS '{}'", listed.join(","));
    execute(&mut building, comment).await?;
    building.close().await?;
    execute(
        setup,
        format!("ALTER DATABASE {BUILDING} RENAME TO {TEMPLATE}"),
    )
    .await
}

async fn leave(database: &str) -> Result<(), sqlx::Error> {
    let mut setup = locked().await?;
    execute(
        &mut setup,
        format!("DROP DATABASE IF EXISTS {database} WITH (FORCE)"),
    )
    .await?;
    let copies: i64 =
        sqlx::query_scalar("SELECT count(*) FROM pg_database WHERE starts_with(datname, $1)")
            .bind(COPY_PREFIX)
            .fetch_one(&mut setup)
            .await?;
    if copies == 0 {
        let created: Option<String> = sqlx::query_scalar(
            "SELECT shobj_description(oid, 'pg_database') FROM pg_database WHERE datname = $1",
        )
        .bind(TEMPLATE)
        .fetch_optional(&mut setup)
        .await?
        .flatten();
        execute(&mut setup, format!("DROP DATABASE IF EXISTS {TEMPLATE}")).await?;
        let created = created.unwrap_or_default();
        drop_roles(&mut setup, created.split(',').map(str::to_owned)).await?;
    }
    setup.close().await
}

fn migrations() -> Vec<String> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations/postgres");
    let mut files: Vec<_> = std::fs::read_dir(&directory)
        .expect("migrations/postgres")
        .map(|entry| entry.expect("directory entry").path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(".up.sql"))
        })
        .collect();
    files.sort();
    files
        .iter()
        .map(|file| std::fs::read_to_string(file).expect("migration file"))
        .collect()
}

fn unique_database_name() -> String {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let since_epoch = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after 1970")
        .as_nanos();
    format!(
        "{COPY_PREFIX}billing_{}_{}_{since_epoch}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    )
}

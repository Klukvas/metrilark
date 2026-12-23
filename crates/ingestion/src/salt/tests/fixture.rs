//! A migrated control-plane database on a real PostgreSQL, reached through
//! the real `salt_rotator` LOGIN.
//!
//! The server is the one `scripts/ci.sh --only integration` starts (compose
//! `control-pg`), found through the same `METRILARK__CONTROL_DB__*` variables
//! the binaries read. Its superuser is used only to build the fixture.
//!
//! Roles are cluster-wide and the baseline migration refuses to run where
//! they already exist, so the migrations are applied once, into a template
//! database, under a cluster-wide advisory lock. Every test then works in its
//! own copy: the grants are the real ones, the salt rows and the rotator's
//! advisory lock are private to the test.
//!
//! The cluster is shared with the steps that follow, so it is left as it was
//! found: a test drops its copy, and the last one also drops the template and
//! the roles the migrations created.
//!
//! Shared within the crate: the control-plane adapter tests
//! (`pg_control::tests::live`) work in the same template under `cp_ingest`.
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool};
use std::collections::BTreeSet;
use std::path::Path;

const TEMPLATE: &str = "metrilark_salt_rotator_template";
/// The template under construction. It gets its final name only once it is
/// complete, so a template that exists is always a whole one.
const BUILDING: &str = "metrilark_salt_rotator_building";
const COPY_PREFIX: &str = "salt_rotator_";
/// Serializes fixture setup and cleanup between test processes of one cluster.
const SETUP_LOCK: i64 = 2_020_527;
/// LOGIN roles the tests connect as. Their passwords are set for every world:
/// a template built by an older fixture may lack one of them.
const LOGINS: [&str; 3] = ["salt_rotator", "cp_ingest", "cp_collector"];

pub(crate) struct World {
    copy: Copy,
    /// Superuser session in the test database, for assertions and seeding.
    pub(crate) admin: PgPool,
}

/// The test's copy of the template. Dropping it cleans up after the test.
struct Copy(String);

impl World {
    pub(crate) async fn new() -> Self {
        let mut setup = locked()
            .await
            .expect("PostgreSQL superuser from METRILARK__CONTROL_DB__*");
        ensure_template(&mut setup).await;
        // Under the setup lock: concurrent ALTER ROLE of one role can fail.
        set_passwords(&mut setup).await.expect("LOGIN passwords");
        let database = unique_database_name();
        execute(
            &mut setup,
            format!("CREATE DATABASE {database} TEMPLATE {TEMPLATE}"),
        )
        .await
        .expect("copy the template");
        // Closing the session releases the setup lock, which the cleanup needs.
        setup.close().await.expect("close setup session");
        let copy = Copy(database);
        let admin = PgPoolOptions::new()
            .max_connections(2)
            .connect_with(superuser(Some(&copy.0)))
            .await
            .expect("superuser in the test database");
        Self { copy, admin }
    }

    pub(crate) fn database(&self) -> &str {
        &self.copy.0
    }

    /// A pool of the real `salt_rotator` LOGIN, as the service would hold.
    pub(crate) async fn rotator_pool(&self, connections: u32) -> PgPool {
        self.login_pool("salt_rotator", connections).await
    }

    /// A pool of one of the real LOGIN roles of [`LOGINS`].
    pub(crate) async fn login_pool(&self, role: &str, connections: u32) -> PgPool {
        assert!(LOGINS.contains(&role), "{role} has no password here");
        PgPoolOptions::new()
            .max_connections(connections)
            // As short as a service's: a test that takes the database away
            // must not wait for the default half a minute.
            .acquire_timeout(std::time::Duration::from_secs(2))
            .connect_with(superuser(Some(&self.copy.0)).username(role))
            .await
            .unwrap_or_else(|error| panic!("{role} LOGIN: {error}"))
    }

    /// One more superuser session, to hold a lock across statements.
    pub(crate) async fn admin_session(&self) -> PgConnection {
        PgConnection::connect_with(&superuser(Some(&self.copy.0)))
            .await
            .expect("superuser in the test database")
    }
}

impl Drop for Copy {
    /// Runs for a failed test too, so its copy and, after the last test, the
    /// roles do not stay in a cluster other steps use. A test that is killed
    /// cannot run it: its copy, the template and the roles then stay.
    fn drop(&mut self) {
        let database = std::mem::take(&mut self.0);
        // The test's own runtime cannot be blocked on from inside it.
        let cleanup = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map(|runtime| runtime.block_on(leave(&database)))
        });
        match cleanup.join() {
            Ok(Ok(Ok(()))) => {}
            failure => eprintln!("salt rotator fixture: cleanup failed: {failure:?}"),
        }
    }
}

/// Unique per test: nextest runs every test in its own process, and a plain
/// `cargo test` runs them as threads of one.
fn unique_database_name() -> String {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let since_epoch = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after 1970")
        .as_nanos();
    format!(
        "{COPY_PREFIX}{}_{}_{since_epoch}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    )
}

fn variable(key: &str) -> Option<String> {
    std::env::var(format!("METRILARK__CONTROL_DB__{key}")).ok()
}

fn password() -> String {
    variable("PASSWORD").expect("METRILARK__CONTROL_DB__PASSWORD")
}

fn superuser(database: Option<&str>) -> PgConnectOptions {
    let fallback = variable("DATABASE").unwrap_or_else(|| "metrilark".to_owned());
    PgConnectOptions::new()
        .host(&variable("HOST").unwrap_or_else(|| "127.0.0.1".to_owned()))
        .port(variable("PORT").map_or(5432, |port| {
            port.parse().expect("METRILARK__CONTROL_DB__PORT")
        }))
        .username(&variable("USER").unwrap_or_else(|| "metrilark".to_owned()))
        .password(&password())
        .database(database.unwrap_or(&fallback))
}

/// A superuser session that holds the setup lock until it is closed.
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

/// Role names come from the catalog; anything but a plain identifier would
/// mean this is not the cluster the fixture built.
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
        "{BUILDING} is left from a run that died while building the template; \
         this cluster is a throwaway, recreate it"
    );
    // Read first: a missing file must fail before anything is created.
    let migrations = migrations();
    let before = roles(setup).await.expect("catalog");
    assert!(
        !before.contains("salt_rotator"),
        "this cluster already has the control-plane roles but not {TEMPLATE}: the rotator tests \
         migrate a cluster themselves, so they need a fresh one (scripts/ci.sh --only integration)"
    );
    if let Err(error) = build(setup, &before, &migrations).await {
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

async fn build(
    setup: &mut PgConnection,
    before: &BTreeSet<String>,
    migrations: &[String],
) -> Result<(), sqlx::Error> {
    execute(setup, format!("CREATE DATABASE {BUILDING}")).await?;
    let mut building = PgConnection::connect_with(&superuser(Some(BUILDING))).await?;
    for sql in migrations {
        // One transaction per file, as `psql -1` applies them in CI.
        execute(&mut building, format!("BEGIN;\n{sql}\nCOMMIT;")).await?;
    }
    // The roles to drop with the template, where the cleanup will find them.
    // Written before the rename: a template never exists without its list.
    let created = roles(&mut building).await?;
    let listed: Vec<&str> = created
        .difference(before)
        .map(String::as_str)
        .filter(|name| plain(name))
        .collect();
    let comment = format!("COMMENT ON DATABASE {BUILDING} IS '{}'", listed.join(","));
    execute(&mut building, comment).await?;
    // A database with a session in it can be neither renamed nor copied.
    building.close().await?;
    execute(
        setup,
        format!("ALTER DATABASE {BUILDING} RENAME TO {TEMPLATE}"),
    )
    .await
}

/// The cluster's own throwaway secret for every LOGIN the tests use; no
/// password lives in the sources. Idempotent.
async fn set_passwords(setup: &mut PgConnection) -> Result<(), sqlx::Error> {
    for role in LOGINS {
        let set_password: String =
            sqlx::query_scalar("SELECT format('ALTER ROLE %I PASSWORD %L', $1::text, $2::text)")
                .bind(role)
                .bind(password())
                .fetch_one(&mut *setup)
                .await?;
        execute(setup, set_password).await?;
    }
    Ok(())
}

/// Drops the test's copy and, when it was the last one, the template and
/// the roles its migrations created.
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

/// The migrations in the order they are applied.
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
    assert!(
        !files.is_empty(),
        "no migrations in {}",
        directory.display()
    );
    files
        .iter()
        .map(|file| std::fs::read_to_string(file).expect("migration file"))
        .collect()
}

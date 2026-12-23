//! Control-plane PostgreSQL fixture for builder live tests.
//!
//! Keep this module free of the analytics warehouse client name so template lint
//! does not treat sqlx `.bind()` as client-side substitution.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool};
use std::collections::BTreeSet;
use std::path::Path;
use uuid::Uuid;

const TEMPLATE: &str = "metrilark_salt_rotator_template";
const BUILDING: &str = "metrilark_salt_rotator_building";
const COPY_PREFIX: &str = "salt_rotator_";
const SETUP_LOCK: i64 = 2_020_527;
const LOGINS: [&str; 3] = ["salt_rotator", "cp_ingest", "cp_collector"];

pub struct CpWorld {
    _copy: CpCopy,
    pub admin: PgPool,
    database: String,
}

struct CpCopy(String);

impl CpWorld {
    pub async fn new() -> Self {
        let mut setup = cp_locked()
            .await
            .expect("PostgreSQL superuser from METRILARK__CONTROL_DB__*");
        cp_ensure_template(&mut setup).await;
        cp_set_passwords(&mut setup).await.expect("LOGIN passwords");
        let database = cp_unique_database_name();
        cp_execute(
            &mut setup,
            format!("CREATE DATABASE {database} TEMPLATE {TEMPLATE}"),
        )
        .await
        .expect("copy the template");
        setup.close().await.expect("close setup session");
        let admin = PgPoolOptions::new()
            .max_connections(2)
            .connect_with(cp_superuser(Some(&database)))
            .await
            .expect("superuser in the test database");
        Self {
            _copy: CpCopy(database.clone()),
            admin,
            database,
        }
    }

    pub async fn collector_pool(&self) -> PgPool {
        PgPoolOptions::new()
            .max_connections(2)
            .acquire_timeout(std::time::Duration::from_secs(2))
            .connect_with(cp_superuser(Some(&self.database)).username("cp_collector"))
            .await
            .expect("cp_collector LOGIN")
    }
}

impl Drop for CpCopy {
    fn drop(&mut self) {
        let database = std::mem::take(&mut self.0);
        let cleanup = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map(|runtime| runtime.block_on(cp_leave(&database)))
        });
        match cleanup.join() {
            Ok(Ok(Ok(()))) => {}
            failure => eprintln!("builder live CP fixture: cleanup failed: {failure:?}"),
        }
    }
}

fn cp_variable(key: &str) -> Option<String> {
    std::env::var(format!("METRILARK__CONTROL_DB__{key}")).ok()
}

fn cp_password() -> String {
    cp_variable("PASSWORD").expect("METRILARK__CONTROL_DB__PASSWORD")
}

fn cp_superuser(database: Option<&str>) -> PgConnectOptions {
    let fallback = cp_variable("DATABASE").unwrap_or_else(|| "metrilark".to_owned());
    PgConnectOptions::new()
        .host(&cp_variable("HOST").unwrap_or_else(|| "127.0.0.1".to_owned()))
        .port(cp_variable("PORT").map_or(5432, |port| {
            port.parse().expect("METRILARK__CONTROL_DB__PORT")
        }))
        .username(&cp_variable("USER").unwrap_or_else(|| "metrilark".to_owned()))
        .password(&cp_password())
        .database(database.unwrap_or(&fallback))
}

async fn cp_locked() -> Result<PgConnection, sqlx::Error> {
    let mut setup = PgConnection::connect_with(&cp_superuser(None)).await?;
    sqlx::query("SELECT pg_advisory_lock($1)")
        .bind(SETUP_LOCK)
        .execute(&mut setup)
        .await?;
    Ok(setup)
}

async fn cp_execute(connection: &mut PgConnection, sql: String) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(AssertSqlSafe(sql))
        .execute(connection)
        .await
        .map(|_| ())
}

async fn cp_database_exists(
    connection: &mut PgConnection,
    name: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)")
        .bind(name)
        .fetch_one(connection)
        .await
}

async fn cp_roles(connection: &mut PgConnection) -> Result<BTreeSet<String>, sqlx::Error> {
    let names: Vec<String> =
        sqlx::query_scalar("SELECT rolname::text FROM pg_roles WHERE rolname !~ '^pg_'")
            .fetch_all(connection)
            .await?;
    Ok(names.into_iter().collect())
}

fn cp_plain(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

async fn cp_drop_roles(
    connection: &mut PgConnection,
    names: impl IntoIterator<Item = String>,
) -> Result<(), sqlx::Error> {
    for name in names.into_iter().filter(|name| cp_plain(name)) {
        cp_execute(connection, format!("DROP ROLE IF EXISTS {name}")).await?;
    }
    Ok(())
}

async fn cp_ensure_template(setup: &mut PgConnection) {
    if cp_database_exists(setup, TEMPLATE).await.expect("catalog") {
        return;
    }
    assert!(
        !cp_database_exists(setup, BUILDING).await.expect("catalog"),
        "{BUILDING} left from a dead build; recreate the cluster"
    );
    let migrations = cp_migrations();
    let before = cp_roles(setup).await.expect("catalog");
    assert!(
        !before.contains("salt_rotator"),
        "cluster has CP roles but not {TEMPLATE}; need a fresh integration cluster"
    );
    if let Err(error) = cp_build(setup, &before, &migrations).await {
        let created = cp_roles(setup).await.unwrap_or_default();
        let _ = cp_execute(
            setup,
            format!("DROP DATABASE IF EXISTS {BUILDING} WITH (FORCE)"),
        )
        .await;
        let _ = cp_drop_roles(setup, created.difference(&before).cloned()).await;
        panic!("building {TEMPLATE}: {error}");
    }
}

async fn cp_build(
    setup: &mut PgConnection,
    before: &BTreeSet<String>,
    migrations: &[String],
) -> Result<(), sqlx::Error> {
    cp_execute(setup, format!("CREATE DATABASE {BUILDING}")).await?;
    let mut building = PgConnection::connect_with(&cp_superuser(Some(BUILDING))).await?;
    for sql in migrations {
        cp_execute(&mut building, format!("BEGIN;\n{sql}\nCOMMIT;")).await?;
    }
    let created = cp_roles(&mut building).await?;
    let listed: Vec<&str> = created
        .difference(before)
        .map(String::as_str)
        .filter(|name| cp_plain(name))
        .collect();
    let comment = format!("COMMENT ON DATABASE {BUILDING} IS '{}'", listed.join(","));
    cp_execute(&mut building, comment).await?;
    building.close().await?;
    cp_execute(
        setup,
        format!("ALTER DATABASE {BUILDING} RENAME TO {TEMPLATE}"),
    )
    .await
}

async fn cp_set_passwords(setup: &mut PgConnection) -> Result<(), sqlx::Error> {
    for role in LOGINS {
        let set_password: String =
            sqlx::query_scalar("SELECT format('ALTER ROLE %I PASSWORD %L', $1::text, $2::text)")
                .bind(role)
                .bind(cp_password())
                .fetch_one(&mut *setup)
                .await?;
        cp_execute(setup, set_password).await?;
    }
    Ok(())
}

async fn cp_leave(database: &str) -> Result<(), sqlx::Error> {
    let mut setup = cp_locked().await?;
    cp_execute(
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
        cp_execute(&mut setup, format!("DROP DATABASE IF EXISTS {TEMPLATE}")).await?;
        let created = created.unwrap_or_default();
        cp_drop_roles(&mut setup, created.split(',').map(str::to_owned)).await?;
    }
    setup.close().await
}

fn cp_migrations() -> Vec<String> {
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

fn cp_unique_database_name() -> String {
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

pub async fn seed_kyiv_project(admin: &PgPool) -> (Uuid, Uuid, Uuid) {
    let mut tx = admin.begin().await.expect("tx");
    let user: Uuid = sqlx::query_scalar(
        "INSERT INTO public.user (email,email_canonical,name) VALUES ($1,$1,$2) RETURNING id",
    )
    .bind(format!("e7b-{}@example.test", Uuid::new_v4().simple()))
    .bind("E7 Builder")
    .fetch_one(&mut *tx)
    .await
    .expect("user");
    let org: Uuid = sqlx::query_scalar(
        "INSERT INTO public.organization (name,created_by,trial_eligible) \
         VALUES ($1,$2,true) RETURNING id",
    )
    .bind(format!("e7-builder-{}", Uuid::new_v4().simple()))
    .bind(user)
    .fetch_one(&mut *tx)
    .await
    .expect("org");
    sqlx::query(
        "INSERT INTO public.membership (organization_id,user_id,role) VALUES ($1,$2,'owner')",
    )
    .bind(org)
    .bind(user)
    .execute(&mut *tx)
    .await
    .expect("membership");
    let project: Uuid = sqlx::query_scalar(
        "INSERT INTO public.project (organization_id,name,timezone) \
         VALUES ($1,'E7','Europe/Kyiv') RETURNING id",
    )
    .bind(org)
    .fetch_one(&mut *tx)
    .await
    .expect("project");
    sqlx::query("INSERT INTO public.project_settings (project_id) VALUES ($1)")
        .bind(project)
        .execute(&mut *tx)
        .await
        .expect("settings");
    let environment: Uuid = sqlx::query_scalar(
        "INSERT INTO public.environment (project_id,kind,hostname_filter_enabled) \
         VALUES ($1,'production',false) RETURNING id",
    )
    .bind(project)
    .fetch_one(&mut *tx)
    .await
    .expect("environment");
    tx.commit().await.expect("commit");
    (org, project, environment)
}

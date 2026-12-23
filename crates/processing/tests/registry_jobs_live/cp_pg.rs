//! Control-plane PostgreSQL fixture for registry live tests.
//!
//! Keep this module free of the analytics warehouse client name so template lint
//! does not treat sqlx `.bind()` as client-side substitution.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use chrono::NaiveDate;
use metrilark_processing::{ObservedEventName, ObservedPropertyKey};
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

pub struct World {
    _copy: Copy,
    pub admin: PgPool,
    database: String,
}

struct Copy(String);

impl World {
    pub async fn new() -> Self {
        let mut setup = locked()
            .await
            .expect("PostgreSQL superuser from METRILARK__CONTROL_DB__*");
        ensure_template(&mut setup).await;
        set_passwords(&mut setup).await.expect("LOGIN passwords");
        let database = unique_database_name();
        execute(
            &mut setup,
            format!("CREATE DATABASE {database} TEMPLATE {TEMPLATE}"),
        )
        .await
        .expect("copy the template");
        setup.close().await.expect("close setup session");
        let admin = PgPoolOptions::new()
            .max_connections(4)
            .connect_with(superuser(Some(&database)))
            .await
            .expect("superuser in the test database");
        Self {
            _copy: Copy(database.clone()),
            admin,
            database,
        }
    }

    pub async fn collector_pool(&self) -> PgPool {
        PgPoolOptions::new()
            .max_connections(4)
            .acquire_timeout(std::time::Duration::from_secs(2))
            .connect_with(superuser(Some(&self.database)).username("cp_collector"))
            .await
            .expect("cp_collector LOGIN")
    }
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
            failure => eprintln!("registry live fixture: cleanup failed: {failure:?}"),
        }
    }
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
    let migrations = migrations();
    let before = roles(setup).await.expect("catalog");
    assert!(
        !before.contains("salt_rotator"),
        "cluster has CP roles but not {TEMPLATE}; need a fresh integration cluster"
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
        "{COPY_PREFIX}{}_{}_{since_epoch}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    )
}

pub async fn seed_project(admin: &PgPool) -> Uuid {
    let mut tx = admin.begin().await.expect("seed tx");
    let owner: Uuid = sqlx::query_scalar(
        "INSERT INTO public.user (email,email_canonical,name) VALUES ($1,$1,$2) RETURNING id",
    )
    .bind(format!("reg-{}@example.test", Uuid::new_v4().simple()))
    .bind("Registry")
    .fetch_one(&mut *tx)
    .await
    .expect("user");
    let org: Uuid = sqlx::query_scalar(
        "INSERT INTO public.organization (name,created_by,trial_eligible) \
         VALUES ('Registry org',$1,false) RETURNING id",
    )
    .bind(owner)
    .fetch_one(&mut *tx)
    .await
    .expect("organization");
    sqlx::query(
        "INSERT INTO public.membership (organization_id,user_id,role) VALUES ($1,$2,'owner')",
    )
    .bind(org)
    .bind(owner)
    .execute(&mut *tx)
    .await
    .expect("membership");
    let project: Uuid = sqlx::query_scalar(
        "INSERT INTO public.project (organization_id,name,timezone) VALUES ($1,'Site','UTC') RETURNING id",
    )
    .bind(org)
    .fetch_one(&mut *tx)
    .await
    .expect("project");
    sqlx::query("INSERT INTO public.project_settings (project_id) VALUES ($1)")
        .bind(project)
        .execute(&mut *tx)
        .await
        .expect("project_settings");
    tx.commit().await.expect("seed commit");
    project
}

pub fn day() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, 1).unwrap()
}

pub fn observed(project: Uuid, key: &str) -> ObservedPropertyKey {
    ObservedPropertyKey {
        project_id: project,
        key: key.into(),
        events_7d: 3,
        max_daily_cardinality: 2,
        first_seen_on: day(),
        last_seen_on: day(),
        redacted_values_7d: 0,
    }
}

pub fn observed_name(project: Uuid, name: &str, events_7d: i64) -> ObservedEventName {
    ObservedEventName {
        project_id: project,
        name: name.into(),
        events_7d,
        source_class: "public_browser".into(),
        first_seen_on: day(),
        last_seen_on: day(),
        names_on_last_day: 1,
    }
}

/// An `event_name_registry` row as an earlier pass left it.
pub async fn insert_name(
    admin: &PgPool,
    project: Uuid,
    name: &str,
    events_7d: i64,
    last_seen_on: NaiveDate,
) {
    sqlx::query(
        "INSERT INTO public.event_name_registry \
         (project_id,name,events_7d,source_class,first_seen_on,last_seen_on) \
         VALUES ($1,$2,$3,'public_browser',$4,$4)",
    )
    .bind(project)
    .bind(name)
    .bind(events_7d)
    .bind(last_seen_on)
    .execute(admin)
    .await
    .expect("insert name");
}

/// `(events_7d, last_seen_on)` of one registry name.
pub async fn name_row(admin: &PgPool, project: Uuid, name: &str) -> (i64, NaiveDate) {
    sqlx::query_as(
        "SELECT events_7d, last_seen_on FROM public.event_name_registry \
         WHERE project_id=$1 AND name=$2",
    )
    .bind(project)
    .bind(name)
    .fetch_one(admin)
    .await
    .expect("name row")
}

pub async fn insert_key(admin: &PgPool, project: Uuid, key: &str, status: &str) {
    // `property_key_deleted_guard` allows status='deleted' only as cp_owner.
    let mut tx = admin.begin().await.expect("insert key tx");
    if status == "deleted" {
        sqlx::query("SET LOCAL ROLE cp_owner")
            .execute(&mut *tx)
            .await
            .expect("set cp_owner");
    }
    sqlx::query(
        "INSERT INTO public.property_key_registry \
         (project_id,key,status,first_seen_on,last_seen_on,events_7d,max_daily_cardinality,probable_identifier,high_cardinality,redacted_values_7d,value_types) \
         VALUES ($1,$2,$3,$4,$4,1,1,false,false,0,'{}')",
    )
    .bind(project)
    .bind(key)
    .bind(status)
    .bind(day())
    .execute(&mut *tx)
    .await
    .expect("insert key");
    tx.commit().await.expect("insert key commit");
}

pub async fn key_row(admin: &PgPool, project: Uuid, key: &str) -> (String, i64, bool) {
    sqlx::query_as(
        "SELECT status, events_7d, probable_identifier FROM public.property_key_registry \
         WHERE project_id=$1 AND key=$2",
    )
    .bind(project)
    .bind(key)
    .fetch_one(admin)
    .await
    .expect("key row")
}

pub async fn live_count(admin: &PgPool, project: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*)::bigint FROM public.property_key_registry \
         WHERE project_id=$1 AND status IS DISTINCT FROM 'deleted'",
    )
    .bind(project)
    .fetch_one(admin)
    .await
    .expect("live count")
}

pub async fn try_collector_upsert_against_deleted(pool: &PgPool, project: Uuid) -> u64 {
    let result = sqlx::query(
        "INSERT INTO public.property_key_registry          (project_id,key,status,value_types,events_7d,max_daily_cardinality,probable_identifier,high_cardinality,redacted_values_7d,first_seen_on,last_seen_on)          VALUES ($1,$2,'allowed','{}',99,99,true,true,7,$3,$3)          ON CONFLICT (project_id,key) DO UPDATE SET            events_7d=99,max_daily_cardinality=99,probable_identifier=true,high_cardinality=true,redacted_values_7d=7          WHERE property_key_registry.status IS DISTINCT FROM 'deleted'",
    )
    .bind(project)
    .bind("email")
    .bind(day())
    .execute(pool)
    .await
    .expect("collector upsert");
    result.rows_affected()
}

/// `(property_key_registry, event_name_registry)` row counts of one project.
pub async fn registry_rows_of(admin: &PgPool, project: Uuid) -> (i64, i64) {
    let keys: i64 =
        sqlx::query_scalar("SELECT count(*) FROM public.property_key_registry WHERE project_id=$1")
            .bind(project)
            .fetch_one(admin)
            .await
            .expect("count keys");
    let names: i64 =
        sqlx::query_scalar("SELECT count(*) FROM public.event_name_registry WHERE project_id=$1")
            .bind(project)
            .fetch_one(admin)
            .await
            .expect("count names");
    (keys, names)
}

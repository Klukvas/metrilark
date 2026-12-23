//! Per-case PostgreSQL databases and the journal clock.
//!
//! Both clusters are migrated once by `run.py`; every case gets a fresh copy
//! of each template (`CREATE DATABASE … TEMPLATE`), because the fixtures share
//! organization and project UUIDs. A copy does not inherit database-level ACL
//! or settings, so they are read from the template and applied again.
//!
//! The journal primary runs under libfaketime with a frozen clock
//! (`journal-clock.Dockerfile`): `clock_timestamp()`, and with it
//! `received_at`, is exactly the instant written to the clock file.
use chrono::{DateTime, Timelike, Utc};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use sqlx::{AssertSqlSafe, PgPool};
use std::str::FromStr;
use std::time::Duration;
use uuid::Uuid;

const FIXTURE: &str = "run tests/e2e-golden/run.py";
/// The frozen clock of the journal primary (journal-clock.Dockerfile).
const CLOCK_FILE: &str = "/var/lib/metrilark-clock/now";
/// Parents that take an hourly leaf (journal.lifecycle_create_leaf).
const LEAF_PARENTS: [&str; 3] = ["event", "dedup_event_key", "dedup_business_key"];

pub fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is required: {FIXTURE}"))
}

pub fn options(url: &str, role: &str, database: &str) -> PgConnectOptions {
    PgConnectOptions::from_str(&url.replacen("postgres@", &format!("{role}@"), 1))
        .expect("fixture url")
        .database(database)
        .ssl_mode(PgSslMode::Disable)
}

pub async fn pool(options: PgConnectOptions, size: u32) -> PgPool {
    PgPoolOptions::new()
        .max_connections(size)
        .acquire_timeout(Duration::from_secs(10))
        .connect_with(options)
        .await
        .expect("fixture pool")
}

/// One cluster of the fixture: its admin URL and the migrated template.
pub struct Cluster {
    pub url: String,
    template: String,
    admin: PgPool,
}

impl Cluster {
    pub async fn new(url_var: &str, template_var: &str) -> Self {
        let url = env(url_var);
        let template = env(template_var);
        let admin = pool(options(&url, "postgres", "postgres"), 2).await;
        Self {
            url,
            template,
            admin,
        }
    }

    /// A fresh copy of the template with the template's ACL and settings.
    pub async fn copy(&self, label: &str) -> String {
        let name = format!("e2e_{label}_{}", Uuid::new_v4().simple());
        let template = quote(&self.template);
        let quoted = quote(&name);
        self.execute(&format!("CREATE DATABASE {quoted} TEMPLATE {template}"))
            .await;
        self.execute(&format!("REVOKE ALL ON DATABASE {quoted} FROM PUBLIC"))
            .await;
        // Grantee 0 is PUBLIC; a NULL ACL is the default (PUBLIC may connect).
        let grants: Vec<(String, Option<String>)> = sqlx::query_as(
            "SELECT a.privilege_type, r.rolname FROM pg_database d \
             CROSS JOIN LATERAL aclexplode(coalesce(d.datacl, acldefault('d', d.datdba))) a \
             LEFT JOIN pg_roles r ON r.oid=a.grantee WHERE d.datname=$1 ORDER BY 2,1",
        )
        .bind(&self.template)
        .fetch_all(&self.admin)
        .await
        .expect("template ACL");
        for (privilege, role) in grants {
            let privilege = match privilege.as_str() {
                "CONNECT" => "CONNECT",
                "CREATE" => "CREATE",
                "TEMPORARY" => "TEMPORARY",
                other => panic!("unexpected database privilege {other}"),
            };
            let grantee = role.as_deref().map_or_else(|| "PUBLIC".to_owned(), quote);
            self.execute(&format!(
                "GRANT {privilege} ON DATABASE {quoted} TO {grantee}"
            ))
            .await;
        }
        let settings: Vec<String> = sqlx::query_scalar(
            "SELECT unnest(s.setconfig) FROM pg_db_role_setting s JOIN pg_database d ON d.oid=s.setdatabase \
             WHERE d.datname=$1 AND s.setrole=0 ORDER BY 1",
        )
        .bind(&self.template)
        .fetch_all(&self.admin)
        .await
        .expect("template settings");
        for setting in settings {
            let (key, value) = setting.split_once('=').expect("name=value");
            assert!(
                key.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.'),
                "setting name {key}"
            );
            self.execute(&format!(
                "ALTER DATABASE {quoted} SET {key} = {}",
                literal(value)
            ))
            .await;
        }
        name
    }

    pub async fn drop_copy(&self, name: &str) {
        self.execute(&format!(
            "DROP DATABASE IF EXISTS {} WITH (FORCE)",
            quote(name)
        ))
        .await;
    }

    async fn execute(&self, sql: &str) {
        sqlx::raw_sql(AssertSqlSafe(sql.to_owned()))
            .execute(&self.admin)
            .await
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    }

    /// Sets the frozen clock of the journal primary (superuser `COPY … TO`).
    pub async fn set_clock(&self, at: DateTime<Utc>) {
        // libfaketime reads the fraction as a float and PostgreSQL truncates
        // to microseconds: half a microsecond more lands on the exact value.
        let nanos = at.timestamp_subsec_micros() * 1000 + 500;
        let value = format!("{}.{nanos:09}", at.format("%Y-%m-%d %H:%M:%S"));
        let sql = format!(
            "COPY (SELECT {}) TO {}",
            literal(&value),
            literal(CLOCK_FILE)
        );
        self.execute(&sql).await;
        let seen: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(&self.admin)
            .await
            .expect("journal clock");
        assert_eq!(seen, at, "journal clock did not follow the clock file");
    }
}

fn quote(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

fn literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// Bootstraps the dataset of a fresh journal copy and attaches the hourly
/// leaves every input needs (no maintenance job runs in the harness).
pub async fn prepare(admin: &PgPool, hours: &[DateTime<Utc>]) {
    let _: Uuid = sqlx::query_scalar("SELECT dataset_id FROM journal.bootstrap_dataset()")
        .fetch_one(admin)
        .await
        .expect("bootstrap dataset");
    let mut hours: Vec<DateTime<Utc>> = hours.iter().map(|at| hour_of(*at)).collect();
    hours.sort();
    hours.dedup();
    for hour in hours {
        for parent in LEAF_PARENTS {
            sqlx::query("SELECT journal.lifecycle_create_leaf($1,$2)")
                .bind(parent)
                .bind(hour)
                .execute(admin)
                .await
                .unwrap_or_else(|error| panic!("{parent} leaf {hour}: {error}"));
        }
    }
}

fn hour_of(at: DateTime<Utc>) -> DateTime<Utc> {
    at.with_minute(0)
        .and_then(|at| at.with_second(0))
        .and_then(|at| at.with_nanosecond(0))
        .expect("hour")
}

/// The latest instant the budget sampler published for this journal.
pub async fn snapshot_written_at(admin: &PgPool) -> Option<DateTime<Utc>> {
    sqlx::query_scalar("SELECT max(written_at) FROM journal.budget_snapshot WHERE scope='global'")
        .fetch_one(admin)
        .await
        .expect("budget snapshot")
}

/// Waits until the sampler has published a snapshot at `at`: ingestion then
/// reads an age of zero whenever it refreshes.
pub async fn await_snapshot(admin: &PgPool, at: DateTime<Utc>) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        if snapshot_written_at(admin)
            .await
            .is_some_and(|written| written >= at)
        {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the budget sampler never published a snapshot at {at}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

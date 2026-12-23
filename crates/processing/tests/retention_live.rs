//! Live CP retention under real `cp_collector` LOGIN (ticket 3-01).
//!
//! Uses the same migrated control-plane template as the salt rotator fixture
//! (`scripts/ci.sh --only integration`).
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use chrono::{DateTime, Days, Duration, NaiveDate, Utc};
use metrilark_processing::{RetentionJob, paid_floor_targets, trial_floor_targets};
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

struct World {
    _copy: Copy,
    admin: PgPool,
    database: String,
}

struct Copy(String);

impl World {
    async fn new() -> Self {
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
            .max_connections(2)
            .connect_with(superuser(Some(&database)))
            .await
            .expect("superuser in the test database");
        Self {
            _copy: Copy(database.clone()),
            admin,
            database,
        }
    }

    async fn collector(&self) -> RetentionJob {
        let pool = PgPoolOptions::new()
            .max_connections(2)
            .acquire_timeout(std::time::Duration::from_secs(2))
            .connect_with(superuser(Some(&self.database)).username("cp_collector"))
            .await
            .expect("cp_collector LOGIN");
        RetentionJob::new(pool)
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
            failure => eprintln!("retention live fixture: cleanup failed: {failure:?}"),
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

struct Seed {
    project: Uuid,
    environment: Uuid,
}

async fn seed_user(admin: &PgPool) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO public.user (email,email_canonical,name) VALUES ($1,$1,$2) RETURNING id",
    )
    .bind(format!("ret-{}@example.test", Uuid::new_v4().simple()))
    .bind("Retention")
    .fetch_one(admin)
    .await
    .expect("user")
}

async fn seed_org(admin: &PgPool, owner: Uuid, trial: bool, name: &str) -> Uuid {
    // membership_owner_check is DEFERRABLE: org+owner must commit together.
    let mut tx = admin.begin().await.expect("seed org tx");
    let org: Uuid = sqlx::query_scalar(
        "INSERT INTO public.organization (name,created_by,trial_eligible) \
         VALUES ($1,$2,$3) RETURNING id",
    )
    .bind(name)
    .bind(owner)
    .bind(trial)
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
    if trial {
        // Trial plan_version fires on UPDATE OF trial_started_at (ingest_plan).
        sqlx::query(
            "UPDATE public.organization \
             SET trial_started_at = date_trunc('hour', now() AT TIME ZONE 'UTC') - interval '1 hour' \
             WHERE id=$1",
        )
        .bind(org)
        .execute(&mut *tx)
        .await
        .expect("trial start");
    }
    tx.commit().await.expect("seed org commit");
    org
}

async fn seed_project(admin: &PgPool, org: Uuid) -> Seed {
    let project: Uuid = sqlx::query_scalar(
        "INSERT INTO public.project (organization_id,name,timezone) VALUES ($1,'Site','UTC') RETURNING id",
    )
    .bind(org)
    .fetch_one(admin)
    .await
    .expect("project");
    sqlx::query("INSERT INTO public.project_settings (project_id) VALUES ($1)")
        .bind(project)
        .execute(admin)
        .await
        .expect("project_settings");
    let environment: Uuid = sqlx::query_scalar(
        "INSERT INTO public.environment (project_id,kind,hostname_filter_enabled) \
         VALUES ($1,'production',false) RETURNING id",
    )
    .bind(project)
    .fetch_one(admin)
    .await
    .expect("environment");
    Seed {
        project,
        environment,
    }
}

async fn ensure_paid_plan(admin: &PgPool) {
    sqlx::query(
        "INSERT INTO public.plan (id,name,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit,self_serve) \
         VALUES ('ret301-paid','Retention paid',1000,120,150,200,10000,false) \
         ON CONFLICT (id) DO NOTHING",
    )
    .execute(admin)
    .await
    .expect("paid plan");
}

async fn floors(admin: &PgPool, project: Uuid) -> (Option<NaiveDate>, Option<NaiveDate>) {
    sqlx::query_as("SELECT raw_floor_date, agg_floor_date FROM public.project WHERE id=$1")
        .bind(project)
        .fetch_one(admin)
        .await
        .expect("floors")
}

async fn digest_count(admin: &PgPool, project: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM public.frozen_day_digest WHERE project_id=$1")
        .bind(project)
        .fetch_one(admin)
        .await
        .expect("digests")
}

async fn gap_count(admin: &PgPool, project: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM public.data_gaps WHERE project_id=$1")
        .bind(project)
        .fetch_one(admin)
        .await
        .expect("gaps")
}

async fn billing_state(admin: &PgPool, org: Uuid) -> String {
    sqlx::query_scalar(
        "SELECT billing_state FROM public.organization_billing_state WHERE organization_id=$1",
    )
    .bind(org)
    .fetch_one(admin)
    .await
    .expect("billing_state")
}

#[tokio::test]
#[ignore = "needs METRILARK__CONTROL_DB__* (scripts/ci.sh --only integration)"]
async fn floors_trial_none_unpaid_paid_internal_and_idempotent() {
    let world = World::new().await;
    let job = world.collector().await;
    let owner = seed_user(&world.admin).await;
    ensure_paid_plan(&world.admin).await;
    let now = DateTime::parse_from_rfc3339("2026-12-07T03:15:00Z")
        .expect("now")
        .with_timezone(&Utc);
    let (trial_raw, trial_agg) = trial_floor_targets(now.date_naive());
    let (paid_raw, paid_agg) = paid_floor_targets(now.date_naive());

    let trial_org = seed_org(&world.admin, owner, true, "trial").await;
    assert_eq!(billing_state(&world.admin, trial_org).await, "trialing");
    let trial = seed_project(&world.admin, trial_org).await;

    let none_org = seed_org(&world.admin, owner, false, "none").await;
    assert_eq!(billing_state(&world.admin, none_org).await, "none");
    let none = seed_project(&world.admin, none_org).await;

    let unpaid_org = seed_org(&world.admin, owner, false, "unpaid").await;
    sqlx::query(
        "INSERT INTO public.subscription (organization_id,plan_id,state,canceled_at,updated_at) \
         VALUES ($1,'ret301-paid','canceled',$2,$2)",
    )
    .bind(unpaid_org)
    .bind(now - Duration::days(40))
    .execute(&world.admin)
    .await
    .expect("canceled subscription");
    sqlx::query("UPDATE public.organization SET unpaid_since=$2 WHERE id=$1")
        .bind(unpaid_org)
        .bind(now - Duration::days(31))
        .execute(&world.admin)
        .await
        .expect("unpaid_since");
    assert_eq!(billing_state(&world.admin, unpaid_org).await, "canceled");
    let unpaid = seed_project(&world.admin, unpaid_org).await;

    let paid_org = seed_org(&world.admin, owner, false, "paid").await;
    sqlx::query(
        "INSERT INTO public.plan_version (organization_id,version,effective_from,limits_effective_at,plan_id,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit) \
         VALUES ($1,1,date_trunc('hour', $2::timestamptz - interval '40 days'),$2::timestamptz - interval '40 days','ret301-paid',1000,120,150,200,10000)",
    )
    .bind(paid_org)
    .bind(now)
    .execute(&world.admin)
    .await
    .expect("paid plan_version");
    sqlx::query(
        "INSERT INTO public.subscription (organization_id,plan_id,state,current_period_end,cancel_at_period_end,updated_at) \
         VALUES ($1,'ret301-paid','active',$2,false,$2)",
    )
    .bind(paid_org)
    .bind(now + Duration::days(20))
    .execute(&world.admin)
    .await
    .expect("active subscription");
    assert_eq!(billing_state(&world.admin, paid_org).await, "active");
    let paid = seed_project(&world.admin, paid_org).await;

    let internal_org = seed_org(&world.admin, owner, false, "internal").await;
    sqlx::query(
        "INSERT INTO public.plan_version (organization_id,version,effective_from,limits_effective_at,plan_id,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit) \
         VALUES ($1,1,date_trunc('hour', $2::timestamptz - interval '1 day'),$2::timestamptz - interval '1 day','internal',NULL,NULL,NULL,NULL,NULL)",
    )
    .bind(internal_org)
    .bind(now)
    .execute(&world.admin)
    .await
    .expect("internal plan_version");
    assert_eq!(billing_state(&world.admin, internal_org).await, "internal");
    let internal = seed_project(&world.admin, internal_org).await;

    let first = job.run_at(now).await.expect("first pass");
    assert!(!first.paused);
    assert!(first.floors_raised >= 5, "{first:?}");

    assert_eq!(
        floors(&world.admin, trial.project).await,
        (Some(trial_raw), Some(trial_agg))
    );
    assert_eq!(
        floors(&world.admin, none.project).await,
        (Some(trial_raw), Some(trial_agg))
    );
    assert_eq!(
        floors(&world.admin, unpaid.project).await,
        (Some(trial_raw), Some(trial_agg))
    );
    assert_eq!(
        floors(&world.admin, paid.project).await,
        (Some(paid_raw), Some(paid_agg))
    );
    assert_eq!(
        floors(&world.admin, internal.project).await,
        (Some(paid_raw), Some(paid_agg))
    );

    let second = job.run_at(now).await.expect("second pass");
    assert_eq!(second.floors_raised, 0);
    assert_eq!(second.digests_deleted, 0);
    assert_eq!(second.gaps_deleted, 0);
}

#[tokio::test]
#[ignore = "needs METRILARK__CONTROL_DB__* (scripts/ci.sh --only integration)"]
async fn digests_gaps_pause_hold_and_utc_day_boundary() {
    let world = World::new().await;
    let job = world.collector().await;
    let owner = seed_user(&world.admin).await;
    let now = DateTime::parse_from_rfc3339("2026-12-07T00:00:00Z")
        .expect("now")
        .with_timezone(&Utc);
    let (trial_raw, trial_agg) = trial_floor_targets(now.date_naive());
    assert_eq!(trial_raw, NaiveDate::from_ymd_opt(2026, 9, 7).unwrap());

    let org = seed_org(&world.admin, owner, true, "pause-hold").await;
    let seed = seed_project(&world.admin, org).await;

    let old = trial_agg.checked_sub_days(Days::new(5)).expect("old");
    let keep = trial_agg;
    sqlx::query(
        "INSERT INTO public.frozen_day_digest \
         (project_id,environment_id,analytic_date,metrics_v,visitors,visits,pageviews,events,dim_hash) \
         VALUES ($1,$2,$3,1,0,0,0,0,decode(repeat('ab',32),'hex')), \
                ($1,$2,$4,1,0,0,0,0,decode(repeat('cd',32),'hex'))",
    )
    .bind(seed.project)
    .bind(seed.environment)
    .bind(old)
    .bind(keep)
    .execute(&world.admin)
    .await
    .expect("digests");

    let old_gap_to = old.and_hms_opt(12, 0, 0).unwrap().and_utc();
    let keep_gap_to = keep.and_hms_opt(12, 0, 0).unwrap().and_utc();
    sqlx::query(
        "INSERT INTO public.data_gaps (project_id,environment_id,from_ts,to_ts,reason) VALUES \
         ($1,$2,$3 - interval '1 hour',$3,'journal_new_epoch'), \
         ($1,$2,$4 - interval '1 hour',$4,'journal_new_epoch')",
    )
    .bind(seed.project)
    .bind(seed.environment)
    .bind(old_gap_to)
    .bind(keep_gap_to)
    .execute(&world.admin)
    .await
    .expect("gaps");

    sqlx::query(
        "INSERT INTO public.maintenance_pause (job,reason,actor) VALUES ('retention','test','test')",
    )
    .execute(&world.admin)
    .await
    .expect("pause retention");
    let paused = job.run_at(now).await.expect("paused");
    assert!(paused.paused);
    assert_eq!(paused.floors_raised, 0);
    assert_eq!(digest_count(&world.admin, seed.project).await, 2);
    assert_eq!(gap_count(&world.admin, seed.project).await, 2);
    assert_eq!(floors(&world.admin, seed.project).await, (None, None));
    sqlx::query("DELETE FROM public.maintenance_pause WHERE job='retention'")
        .execute(&world.admin)
        .await
        .expect("clear retention pause");

    sqlx::query(
        "INSERT INTO public.maintenance_pause (job,reason,actor) VALUES ('all','test','test')",
    )
    .execute(&world.admin)
    .await
    .expect("pause all");
    assert!(job.run_at(now).await.expect("paused all").paused);
    sqlx::query("DELETE FROM public.maintenance_pause WHERE job='all'")
        .execute(&world.admin)
        .await
        .expect("clear all pause");

    // data-model.md registry_hold: retention skips held project/organization rows.
    sqlx::query(
        "INSERT INTO public.registry_hold (registry_seq,kind,organization_id,project_id,held_at) \
         VALUES (nextval('public.deletion_registry_seq'),'project',$1,$2,now())",
    )
    .bind(org)
    .bind(seed.project)
    .execute(&world.admin)
    .await
    .expect("hold");
    let held = job.run_at(now).await.expect("held");
    assert_eq!(held.held_skipped, 1);
    assert_eq!(held.floors_raised, 0);
    assert_eq!(floors(&world.admin, seed.project).await, (None, None));
    sqlx::query("UPDATE public.registry_hold SET voided_at=now() WHERE project_id=$1")
        .bind(seed.project)
        .execute(&world.admin)
        .await
        .expect("void hold");

    let ran = job.run_at(now).await.expect("unpaused");
    assert!(!ran.paused);
    assert_eq!(
        floors(&world.admin, seed.project).await,
        (Some(trial_raw), Some(trial_agg))
    );
    assert_eq!(digest_count(&world.admin, seed.project).await, 1);
    assert_eq!(gap_count(&world.admin, seed.project).await, 1);
}

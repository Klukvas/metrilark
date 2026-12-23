//! The real cycle on a real PostgreSQL under the real `salt_rotator` LOGIN,
//! driven by the rotator's clock hook.
//!
//! What the role may not do (read `salt`, touch `maintenance_pause`) is the
//! closed grant list of `scripts/ci/cp_model_parity.py` and the denied reads
//! of `scripts/ci/cp_behavior.py`; the two denials asserted here only tie
//! this fixture to that role.
use super::super::{CycleOutcome, Reason, Rotator, set_clock};
use super::fixture::World;
use super::recorder::Recorded;
use chrono::{DateTime, NaiveDate, Utc};
use sqlx::PgPool;

const CYCLES: &str = "salt_rotator_cycles_total";
const OVERDUE: &str = "visitor_salt_overdue_seconds";
const LAST_READ: &str = "salt_rotator_last_read_timestamp_seconds";

/// The clock hook is one per process. nextest gives every test its own
/// process; a plain `cargo test` runs them as threads, one at a time here.
static CLOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn utc(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text)
        .expect("instant")
        .with_timezone(&Utc)
}

fn day(year: i32, month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, day).expect("date")
}

/// One cycle at `instant` by the rotator's clock; a failure by its reason.
async fn at(rotator: &mut Rotator, instant: &str) -> Result<CycleOutcome, Reason> {
    set_clock(Some(utc(instant)));
    rotator.cycle().await.map_err(|error| error.reason)
}

/// Waits for the server to end a session that the client has already left.
async fn until_unlocked(world: &World) {
    for _ in 0..100 {
        if lock_holders(world).await == 0 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("the rotator's advisory lock is still held");
}

async fn seed(world: &World, zone: &str, date: NaiveDate) {
    sqlx::query("INSERT INTO public.visitor_salt (timezone, local_date) VALUES ($1, $2)")
        .bind(zone)
        .bind(date)
        .execute(&world.admin)
        .await
        .expect("seed a salt row");
}

async fn rows(world: &World) -> Vec<(String, NaiveDate)> {
    sqlx::query_as("SELECT timezone, local_date FROM public.visitor_salt ORDER BY 1, 2")
        .fetch_all(&world.admin)
        .await
        .expect("salt rows")
}

async fn admin(world: &World, sql: &'static str) {
    sqlx::raw_sql(sql)
        .execute(&world.admin)
        .await
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

/// Sessions of this database that hold the rotator's advisory lock.
async fn lock_holders(world: &World) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM pg_locks l JOIN pg_database d ON d.oid = l.database \
         WHERE l.locktype = 'advisory' AND l.granted AND d.datname = current_database() \
           AND l.classid = 0 AND l.objid = 2020511",
    )
    .fetch_one(&world.admin)
    .await
    .expect("pg_locks")
}

async fn vacuums(world: &World) -> i64 {
    sqlx::query_scalar(
        "SELECT vacuum_count FROM pg_stat_all_tables \
         WHERE schemaname = 'public' AND relname = 'visitor_salt'",
    )
    .fetch_one(&world.admin)
    .await
    .expect("pg_stat_all_tables")
}

/// SQLSTATE of a statement the `salt_rotator` role must not be able to run.
async fn denied(pool: &PgPool, sql: &'static str) -> String {
    let error = sqlx::raw_sql(sql)
        .execute(pool)
        .await
        .expect_err("the statement must be refused");
    error
        .as_database_error()
        .and_then(|error| error.code())
        .map(|code| code.into_owned())
        .unwrap_or_else(|| panic!("{sql}: {error}"))
}

async fn finish(world: World, pool: PgPool) {
    set_clock(None);
    pool.close().await;
    drop(world);
}

#[tokio::test]
#[ignore = "needs a PostgreSQL superuser in METRILARK__CONTROL_DB__*"]
async fn salt_is_created_inside_the_last_hour_and_deleted_on_time() {
    let world = World::new().await;
    let _clock = CLOCK.lock().await;
    let recorded = Recorded::default();
    let _metrics = metrics::set_default_local_recorder(&recorded);
    let pool = world.rotator_pool(4).await;
    let mut rotator = Rotator::new(pool.clone());
    // Asia/Tokyo is UTC+9 all year: local 2027-01-11 starts at 15:00Z.
    let (today, tomorrow) = (day(2027, 1, 10), day(2027, 1, 11));
    seed(&world, "Asia/Tokyo", today).await;
    let nothing = Ok(CycleOutcome::Rotated {
        inserted: 0,
        deleted: 0,
    });

    let vacuumed = vacuums(&world).await;
    assert_eq!(at(&mut rotator, "2027-01-10T13:59:59Z").await, nothing);
    assert_eq!(rows(&world).await, [("Asia/Tokyo".to_owned(), today)]);
    // Also with nothing to delete: the other instance may have stopped
    // between its delete and its VACUUM.
    assert_eq!(vacuums(&world).await, vacuumed + 1);

    let created = at(&mut rotator, "2027-01-10T14:00:00Z").await;
    assert_eq!(
        created,
        Ok(CycleOutcome::Rotated {
            inserted: 1,
            deleted: 0
        })
    );
    let salt_bytes: i32 = sqlx::query_scalar(
        "SELECT octet_length(salt) FROM public.visitor_salt WHERE local_date = $1",
    )
    .bind(tomorrow)
    .fetch_one(&world.admin)
    .await
    .expect("the salt comes from the column default");
    assert_eq!(salt_bytes, 32);

    assert_eq!(at(&mut rotator, "2027-01-10T15:04:59Z").await, nothing);
    assert_eq!(rows(&world).await.len(), 2, "still inside its usage window");

    let vacuumed = vacuums(&world).await;
    let deleted = at(&mut rotator, "2027-01-10T15:05:00Z").await;
    assert_eq!(
        deleted,
        Ok(CycleOutcome::Rotated {
            inserted: 0,
            deleted: 1
        })
    );
    assert_eq!(rows(&world).await, [("Asia/Tokyo".to_owned(), tomorrow)]);
    assert_eq!(
        vacuums(&world).await,
        vacuumed + 1,
        "VACUUM follows a delete"
    );

    assert_eq!(
        recorded.counter(&format!("{CYCLES}{{result=\"rotated\"}}")),
        4
    );
    assert_eq!(recorded.gauge(OVERDUE), Some(0.0));
    assert_eq!(
        recorded.gauge("salt_rotator_last_rotation_timestamp_seconds"),
        Some(utc("2027-01-10T15:05:00Z").timestamp() as f64)
    );
    finish(world, pool).await;
}

#[tokio::test]
#[ignore = "needs a PostgreSQL superuser in METRILARK__CONTROL_DB__*"]
async fn a_date_without_a_midnight_is_created_and_its_predecessor_deleted() {
    let world = World::new().await;
    let _clock = CLOCK.lock().await;
    let pool = world.rotator_pool(4).await;
    let mut rotator = Rotator::new(pool.clone());
    // Africa/Cairo jumps from 00:00 to 01:00 on 2027-04-30: the date starts
    // at 2027-04-29T22:00:00Z and has no midnight.
    let (before, skipped) = (day(2027, 4, 29), day(2027, 4, 30));
    seed(&world, "Africa/Cairo", before).await;

    let created = at(&mut rotator, "2027-04-29T21:00:00Z").await;
    assert_eq!(
        created,
        Ok(CycleOutcome::Rotated {
            inserted: 1,
            deleted: 0
        })
    );
    let deleted = at(&mut rotator, "2027-04-29T22:05:00Z").await;
    assert_eq!(
        deleted,
        Ok(CycleOutcome::Rotated {
            inserted: 0,
            deleted: 1
        })
    );
    assert_eq!(rows(&world).await, [("Africa/Cairo".to_owned(), skipped)]);
    finish(world, pool).await;
}

#[tokio::test]
#[ignore = "needs a PostgreSQL superuser in METRILARK__CONTROL_DB__*"]
async fn the_lock_is_free_after_every_cycle_of_a_pooled_service() {
    let world = World::new().await;
    let _clock = CLOCK.lock().await;
    let pool = world.rotator_pool(4).await;
    let mut rotator = Rotator::new(pool.clone());
    // A service also answers readiness probes, so its pool holds several
    // idle sessions and consecutive statements land on different ones.
    let idle = [
        pool.acquire().await.expect("session"),
        pool.acquire().await.expect("session"),
        pool.acquire().await.expect("session"),
    ];
    drop(idle);
    seed(&world, "UTC", day(2027, 1, 10)).await;

    for instant in [
        "2027-01-10T12:00:00Z",
        "2027-01-10T23:30:00Z",
        "2027-01-11T00:05:00Z",
    ] {
        let outcome = at(&mut rotator, instant).await;
        assert!(
            matches!(outcome, Ok(CycleOutcome::Rotated { .. })),
            "{instant}: {outcome:?}"
        );
        assert_eq!(lock_holders(&world).await, 0, "{instant}: lock left behind");
    }
    // The other node can lead at once (superuser still has direct advisory EXECUTE).
    let mut other = world.admin_session().await;
    let acquired: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock(2020511)")
        .fetch_one(&mut other)
        .await
        .expect("advisory lock");
    assert!(acquired);
    drop(other);
    finish(world, pool).await;
}

#[tokio::test]
#[ignore = "needs a PostgreSQL superuser in METRILARK__CONTROL_DB__*"]
async fn a_standby_only_observes_and_leads_once_the_lock_is_free() {
    let world = World::new().await;
    let _clock = CLOCK.lock().await;
    let recorded = Recorded::default();
    let _metrics = metrics::set_default_local_recorder(&recorded);
    let pool = world.rotator_pool(4).await;
    let mut rotator = Rotator::new(pool.clone());
    let stale = day(2027, 1, 10);
    seed(&world, "UTC", stale).await;
    let mut leader = world.admin_session().await;
    sqlx::query("SELECT pg_advisory_lock(2020511)")
        .execute(&mut leader)
        .await
        .expect("the other node leads");

    // Usage ended at 00:05Z, the deadline is 01:05Z: 20 minutes overdue.
    let standby = at(&mut rotator, "2027-01-11T01:25:00Z").await;
    assert_eq!(standby, Ok(CycleOutcome::Standby));
    assert_eq!(rows(&world).await, [("UTC".to_owned(), stale)]);
    assert_eq!(recorded.gauge(OVERDUE), Some(1200.0));
    assert_eq!(
        recorded.counter(&format!("{CYCLES}{{result=\"standby\"}}")),
        1
    );

    // The lock goes with the leader's session, which the server ends on its own time.
    drop(leader);
    until_unlocked(&world).await;
    assert_eq!(
        at(&mut rotator, "2027-01-11T01:26:00Z").await,
        Ok(CycleOutcome::Rotated {
            inserted: 0,
            deleted: 1
        })
    );
    assert_eq!(recorded.gauge(OVERDUE), Some(0.0));
    finish(world, pool).await;
}

#[tokio::test]
#[ignore = "needs a PostgreSQL superuser in METRILARK__CONTROL_DB__*"]
async fn a_cycle_that_cannot_unlock_still_frees_the_lock() {
    let world = World::new().await;
    let _clock = CLOCK.lock().await;
    let pool = world.rotator_pool(4).await;
    let mut rotator = Rotator::new(pool.clone());
    admin(
        &world,
        "REVOKE EXECUTE ON FUNCTION public.salt_leader_release() FROM salt_rotator",
    )
    .await;

    for _ in 0..3 {
        // Standby here would mean the previous cycle's session kept the lock.
        assert_eq!(
            at(&mut rotator, "2027-01-10T12:00:00Z").await,
            Err(Reason::Unlock)
        );
        until_unlocked(&world).await;
    }
    finish(world, pool).await;
}

#[tokio::test]
#[ignore = "needs a PostgreSQL superuser in METRILARK__CONTROL_DB__*"]
async fn maintenance_pause_does_not_stop_the_rotator() {
    let world = World::new().await;
    let _clock = CLOCK.lock().await;
    let pool = world.rotator_pool(4).await;
    let mut rotator = Rotator::new(pool.clone());
    admin(
        &world,
        "INSERT INTO public.maintenance_pause (job, reason) VALUES ('all', 'restore drill')",
    )
    .await;
    let (today, tomorrow) = (day(2027, 1, 10), day(2027, 1, 11));
    seed(&world, "UTC", today).await;

    assert_eq!(
        at(&mut rotator, "2027-01-10T23:00:00Z").await,
        Ok(CycleOutcome::Rotated {
            inserted: 1,
            deleted: 0
        })
    );
    assert_eq!(
        at(&mut rotator, "2027-01-11T00:05:00Z").await,
        Ok(CycleOutcome::Rotated {
            inserted: 0,
            deleted: 1
        })
    );
    assert_eq!(rows(&world).await, [("UTC".to_owned(), tomorrow)]);

    const INSUFFICIENT_PRIVILEGE: &str = "42501";
    assert_eq!(
        denied(&pool, "SELECT job FROM public.maintenance_pause").await,
        INSUFFICIENT_PRIVILEGE
    );
    assert_eq!(
        denied(&pool, "SELECT salt FROM public.visitor_salt").await,
        INSUFFICIENT_PRIVILEGE
    );
    finish(world, pool).await;
}

#[tokio::test]
#[ignore = "needs a PostgreSQL superuser in METRILARK__CONTROL_DB__*"]
async fn a_logged_table_gets_no_new_salt_but_loses_due_rows_and_is_reported() {
    let world = World::new().await;
    let _clock = CLOCK.lock().await;
    let recorded = Recorded::default();
    let _metrics = metrics::set_default_local_recorder(&recorded);
    let pool = world.rotator_pool(4).await;
    let mut rotator = Rotator::new(pool.clone());
    admin(&world, "ALTER TABLE public.visitor_salt SET LOGGED").await;
    // At 14:30Z the UTC row of the 10th is due, and Asia/Tokyo's 12th starts
    // in half an hour.
    seed(&world, "UTC", day(2027, 1, 10)).await;
    seed(&world, "Asia/Tokyo", day(2027, 1, 11)).await;

    assert_eq!(
        at(&mut rotator, "2027-01-11T14:30:00Z").await,
        Err(Reason::NotUnlogged)
    );
    assert_eq!(
        rows(&world).await,
        [("Asia/Tokyo".to_owned(), day(2027, 1, 11))],
        "the due row is gone and nothing was created"
    );
    assert_eq!(
        recorded.counter("salt_rotator_failures_total{reason=\"not_unlogged\"}"),
        1
    );
    assert_eq!(
        recorded.counter(&format!("{CYCLES}{{result=\"failed\"}}")),
        1
    );
    finish(world, pool).await;
}

#[tokio::test]
#[ignore = "needs a PostgreSQL superuser in METRILARK__CONTROL_DB__*"]
async fn a_row_that_cannot_be_deleted_stays_reported_as_overdue() {
    let world = World::new().await;
    let _clock = CLOCK.lock().await;
    let recorded = Recorded::default();
    let _metrics = metrics::set_default_local_recorder(&recorded);
    let pool = world.rotator_pool(4).await;
    let mut rotator = Rotator::new(pool.clone());
    admin(
        &world,
        "REVOKE DELETE ON TABLE public.visitor_salt FROM salt_rotator",
    )
    .await;
    seed(&world, "UTC", day(2027, 1, 10)).await;

    // Usage ended at 00:05Z, the deadline is 01:05Z: 15 minutes and a second overdue.
    set_clock(Some(utc("2027-01-11T01:20:01Z")));
    let failure = rotator.cycle().await.expect_err("the delete is refused");
    assert_eq!(failure.reason, Reason::Delete);
    assert_eq!(failure.sqlstate.as_deref(), Some("42501"));
    assert_eq!(recorded.gauge(OVERDUE), Some(901.0));
    assert_eq!(
        recorded.counter("salt_rotator_failures_total{reason=\"delete\"}"),
        1
    );
    assert_eq!(lock_holders(&world).await, 0, "a failed cycle unlocks too");
    finish(world, pool).await;
}

#[tokio::test]
#[ignore = "needs a PostgreSQL superuser in METRILARK__CONTROL_DB__*"]
async fn a_rotator_that_loses_the_database_keeps_reporting_what_it_saw() {
    let world = World::new().await;
    let _clock = CLOCK.lock().await;
    let recorded = Recorded::default();
    let _metrics = metrics::set_default_local_recorder(&recorded);
    let pool = world.rotator_pool(4).await;
    let mut rotator = Rotator::new(pool.clone());
    seed(&world, "UTC", day(2027, 1, 10)).await;
    assert!(at(&mut rotator, "2027-01-10T12:00:00Z").await.is_ok());
    assert_eq!(recorded.gauge(OVERDUE), Some(0.0));

    // Nobody but a superuser can open a session any more: a password that
    // was rotated, a broken pg_hba.
    let refuse = format!("ALTER DATABASE {} CONNECTION LIMIT 0", world.database());
    sqlx::raw_sql(sqlx::AssertSqlSafe(refuse))
        .execute(&world.admin)
        .await
        .expect("connection limit");
    assert_eq!(
        at(&mut rotator, "2027-01-11T01:20:01Z").await,
        Err(Reason::Connect)
    );
    // The row it saw at noon is now 15 minutes and a second past its deadline,
    // and the reading is marked as the one from noon.
    assert_eq!(recorded.gauge(OVERDUE), Some(901.0));
    assert_eq!(
        recorded.gauge(LAST_READ),
        Some(utc("2027-01-10T12:00:00Z").timestamp() as f64)
    );
    assert_eq!(
        recorded.counter("salt_rotator_failures_total{reason=\"connect\"}"),
        1
    );
    finish(world, pool).await;
}

#[tokio::test]
#[ignore = "needs a PostgreSQL superuser in METRILARK__CONTROL_DB__*"]
async fn a_stuck_vacuum_is_abandoned_reported_and_retried() {
    let world = World::new().await;
    let _clock = CLOCK.lock().await;
    let recorded = Recorded::default();
    let _metrics = metrics::set_default_local_recorder(&recorded);
    let pool = world.rotator_pool(4).await;
    let mut rotator = Rotator::new(pool.clone()).with_limit(std::time::Duration::from_secs(3));
    seed(&world, "UTC", day(2027, 1, 10)).await;
    assert!(at(&mut rotator, "2027-01-10T12:00:00Z").await.is_ok());

    // SHARE UPDATE EXCLUSIVE lets the delete through and makes VACUUM wait,
    // as a long maintenance statement on the table would.
    let mut blocker = world.admin_session().await;
    sqlx::raw_sql("BEGIN; LOCK TABLE public.visitor_salt IN SHARE UPDATE EXCLUSIVE MODE")
        .execute(&mut blocker)
        .await
        .expect("table lock");
    assert_eq!(
        at(&mut rotator, "2027-01-11T00:05:00Z").await,
        Err(Reason::Timeout)
    );
    assert!(
        rows(&world).await.is_empty(),
        "the row was deleted before the wait"
    );
    assert_eq!(
        recorded.counter("salt_rotator_failures_total{reason=\"timeout\"}"),
        1
    );

    // The abandoned session ends once its statement can: the lock goes with it.
    sqlx::raw_sql("ROLLBACK")
        .execute(&mut blocker)
        .await
        .expect("release the table");
    until_unlocked(&world).await;
    let vacuumed = vacuums(&world).await;
    assert_eq!(
        at(&mut rotator, "2027-01-11T00:06:00Z").await,
        Ok(CycleOutcome::Rotated {
            inserted: 0,
            deleted: 0
        })
    );
    assert_eq!(
        vacuums(&world).await,
        vacuumed + 1,
        "the VACUUM that did not finish is run again"
    );
    finish(world, pool).await;
}

#[tokio::test]
#[ignore = "needs a PostgreSQL superuser in METRILARK__CONTROL_DB__*"]
async fn a_missing_table_is_a_failed_persistence_check() {
    let world = World::new().await;
    let _clock = CLOCK.lock().await;
    let pool = world.rotator_pool(4).await;
    let mut rotator = Rotator::new(pool.clone());
    admin(
        &world,
        "ALTER TABLE public.visitor_salt RENAME TO visitor_salt_moved",
    )
    .await;

    assert_eq!(
        at(&mut rotator, "2027-01-10T12:00:00Z").await,
        Err(Reason::PersistenceCheck)
    );
    assert_eq!(lock_holders(&world).await, 0);
    finish(world, pool).await;
}

#[tokio::test]
#[ignore = "needs a PostgreSQL superuser in METRILARK__CONTROL_DB__*"]
async fn a_rotator_that_never_read_the_table_reports_no_overdue_value() {
    let world = World::new().await;
    let _clock = CLOCK.lock().await;
    let recorded = Recorded::default();
    let _metrics = metrics::set_default_local_recorder(&recorded);
    let pool = world.rotator_pool(4).await;
    let mut rotator = Rotator::new(pool.clone());
    seed(&world, "UTC", day(2027, 1, 10)).await;
    let refuse = format!("ALTER DATABASE {} CONNECTION LIMIT 0", world.database());
    sqlx::raw_sql(sqlx::AssertSqlSafe(refuse))
        .execute(&world.admin)
        .await
        .expect("connection limit");
    // The pool opened one session before the limit; without it the first
    // cycle has to open its own.
    pool.acquire()
        .await
        .expect("the session opened with the pool")
        .close()
        .await
        .expect("close");

    assert_eq!(
        at(&mut rotator, "2027-01-11T01:20:01Z").await,
        Err(Reason::Connect)
    );
    // A zero here would say that nothing is overdue, and the row is.
    assert_eq!(recorded.gauge(OVERDUE), None);
    assert_eq!(recorded.gauge(LAST_READ), None);
    assert_eq!(
        recorded.counter(&format!("{CYCLES}{{result=\"failed\"}}")),
        1
    );
    finish(world, pool).await;
}

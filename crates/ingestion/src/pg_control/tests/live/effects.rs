//! Side effects and failure paths: the key stamp, the salt storage check
//! and a load cut off by its deadline.
//!
//! These run on a shared, loaded CI machine with no retries: upper bounds
//! are seconds, and anything that settles asynchronously is polled up to a
//! common limit instead of being checked once.
use super::super::super::engine::{ControlCore, LOAD_DEADLINE};
use super::super::super::{PgControl, SaltStorageError, verify_salt_storage};
use super::super::fakes::{LIMITS, open_budget_source};
use super::{Live, ManualClock, admin_exec, backend, loader, primary, public};
use crate::http::{ControlPlane, Lookup, Resolved};
use chrono::{DateTime, DurationRound, TimeDelta, Utc};
use sha2::{Digest, Sha256};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::future::Future;
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

/// How long anything asynchronous may take to show before a test fails.
const SETTLE: Duration = Duration::from_secs(20);

type Stamps = (Option<DateTime<Utc>>, Option<DateTime<Utc>>);

async fn stamps(live: &Live, key: Uuid) -> Stamps {
    sqlx::query_as("SELECT last_used_at, browser_use_seen_at FROM public.backend_key WHERE id = $1")
        .bind(key)
        .fetch_one(live.admin())
        .await
        .expect("backend key row")
}

/// Polls `probe` until it yields something, for at most [`SETTLE`].
async fn eventually<T, F, Fut>(mut probe: F) -> Option<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Option<T>>,
{
    let deadline = Instant::now() + SETTLE;
    loop {
        if let Some(found) = probe().await {
            return Some(found);
        }
        if Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn hour() -> DateTime<Utc> {
    Utc::now()
        .duration_trunc(TimeDelta::hours(1))
        .expect("hour")
}

/// The adapter of a service; its budget pool can never connect, so nothing
/// here can come from it.
fn control(pool: sqlx::PgPool) -> PgControl {
    let journal = PgPoolOptions::new().connect_lazy_with(PgConnectOptions::new().port(1));
    PgControl::new(pool, journal, 1)
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/ci.sh --only integration"]
async fn a_browser_use_of_a_backend_key_reaches_the_row_through_the_hook() {
    let live = Live::new("Europe/Berlin").await;
    let key = live.seed.backend_id;
    assert_eq!(stamps(&live, key).await, (None, None));
    let record = primary(&live.core(&ManualClock::real()), &backend()).await;
    let before = hour();
    // Kept alive to the end: its stamp connection is looked for below.
    let control = control(live.pool.clone());
    control.key_used(&record, true);
    let seen = eventually(|| async {
        let seen = stamps(&live, key).await;
        seen.1.is_some().then_some(seen)
    })
    .await
    .expect("stamped");
    // The stamp is the hour of the call; the call may straddle an hour.
    let after = hour();
    assert!(
        [before, after].contains(&seen.0.expect("last_used_at")),
        "{seen:?}"
    );
    assert_eq!(seen.0, seen.1, "hour precision, both columns");
    // The stamp's own connection, visible apart from the loader's. Only in
    // this test's database: role and suffix are shared by parallel tests.
    let stamp_sessions: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND usename = 'cp_ingest' AND application_name LIKE '%-key-stamp'")
        .fetch_one(live.admin())
        .await
        .expect("pg_stat_activity");
    assert_eq!(stamp_sessions, 1);
}

/// Stamps tried after the lock is gone, one key each.
const ATTEMPTS: usize = 10;

/// Backend keys beyond the seeded one, each with its own secret.
async fn more_keys(live: &Live, count: usize) -> Vec<Uuid> {
    let mut keys = Vec::new();
    for n in 0..count {
        let id: Uuid = sqlx::query_scalar("INSERT INTO public.backend_key (environment_id, name, prefix, secret_hash, display_suffix) VALUES ($1, 'more', 'mlk_prod_sk_', $2, 'more') RETURNING id")
            .bind(live.seed.production)
            .bind(Sha256::digest(format!("more-{n}").as_bytes()).to_vec())
            .fetch_one(live.admin())
            .await
            .expect("backend key");
        keys.push(id);
    }
    keys
}

/// Before the stamps had their own connection, a stamp stuck on the locked
/// row kept a connection of the loader's pool until the server answered.
/// The loader here has a single connection, so a stamp on its pool would
/// take it and no lookup below could run.
#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/ci.sh --only integration"]
async fn stamps_stuck_on_a_locked_row_leave_the_loader_pool_alone() {
    let live = Live::new("Europe/Berlin").await;
    let keys = more_keys(&live, 3 + ATTEMPTS).await;
    let (locked, free) = keys.split_at(3);
    let control = control(live.world.login_pool("cp_ingest", 1).await);
    let record = resolved(control.refresh(&backend()).await);
    let mut holder = live.world.admin_session().await;
    let ids: Vec<String> = locked.iter().map(|id| format!("'{id}'")).collect();
    let lock = format!(
        "BEGIN; SELECT 1 FROM public.backend_key WHERE id IN ({}) FOR UPDATE",
        ids.join(",")
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(lock))
        .execute(&mut holder)
        .await
        .expect("row lock");
    for key in locked {
        control.key_used(
            &Resolved {
                key_id: *key,
                ..record.clone()
            },
            true,
        );
    }
    // The first stamp waits on the lock through the whole window: 2 s is
    // shorter than its 5 s send limit, so it holds its connection until the
    // ROLLBACK below; the others wait for the slot or are skipped.
    let until = Instant::now() + Duration::from_secs(2);
    while Instant::now() < until {
        assert!(matches!(
            control.refresh(&backend()).await,
            Lookup::Resolved(_)
        ));
        assert!(matches!(
            control.refresh(&public()).await,
            Lookup::Resolved(_)
        ));
    }
    sqlx::raw_sql("ROLLBACK")
        .execute(&mut holder)
        .await
        .expect("unlock");
    // The stamp connection is free once the server answered the stuck send;
    // until then a stamp fails, and its key waits five minutes for the
    // next one. So every attempt stamps a key of its own.
    let mut stamped = false;
    for key in free {
        control.key_used(
            &Resolved {
                key_id: *key,
                ..record.clone()
            },
            true,
        );
        tokio::time::sleep(SETTLE / ATTEMPTS as u32).await;
        if stamps(&live, *key).await.1.is_some() {
            stamped = true;
            break;
        }
    }
    assert!(stamped, "a stamp goes through after the lock");
}

fn resolved(lookup: Lookup) -> Resolved {
    super::resolved(lookup)
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/ci.sh --only integration"]
async fn salt_storage_must_stay_unlogged() {
    let live = Live::new("Europe/Berlin").await;
    assert_eq!(verify_salt_storage(&live.pool).await, Ok(()));
    admin_exec(live.admin(), "ALTER TABLE public.visitor_salt SET LOGGED").await;
    assert_eq!(
        verify_salt_storage(&live.pool).await,
        Err(SaltStorageError::NotUnlogged)
    );
    admin_exec(
        live.admin(),
        "ALTER TABLE public.visitor_salt RENAME TO visitor_salt_gone",
    )
    .await;
    assert_eq!(
        verify_salt_storage(&live.pool).await,
        Err(SaltStorageError::Missing)
    );
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/ci.sh --only integration"]
async fn adapter_refuses_existing_salts_until_restarted_after_storage_repair() {
    for refusal in [SaltStorageError::NotUnlogged, SaltStorageError::Missing] {
        let live = Live::new("Europe/Berlin").await;
        let core = live.core(&ManualClock::real());
        assert!(!primary(&core, &public()).await.context.salts.is_empty());
        let before: i64 = sqlx::query_scalar("SELECT count(*) FROM public.visitor_salt")
            .fetch_one(live.admin())
            .await
            .expect("salt count");
        let (break_storage, repair_storage) = match refusal {
            SaltStorageError::NotUnlogged => (
                "ALTER TABLE public.visitor_salt SET LOGGED",
                "ALTER TABLE public.visitor_salt SET UNLOGGED",
            ),
            SaltStorageError::Missing => (
                "ALTER TABLE public.visitor_salt RENAME TO visitor_salt_gone",
                "ALTER TABLE public.visitor_salt_gone RENAME TO visitor_salt",
            ),
            SaltStorageError::Unavailable => unreachable!(),
        };
        admin_exec(live.admin(), break_storage).await;
        let adapter = PgControl::new(live.pool.clone(), live.pool.clone(), 1);
        assert_eq!(adapter.ensure_salt_storage().await, Err(refusal));
        admin_exec(live.admin(), repair_storage).await;
        // A repaired table does not clear the refusal of a running adapter.
        assert!(!adapter.salt_storage_confirmed());
        assert_eq!(adapter.salt_storage_refusal(), Some(refusal));
        assert_eq!(adapter.ensure_salt_storage().await, Err(refusal));
        assert!(matches!(
            adapter.lookup(&public()).await,
            Lookup::Unavailable
        ));
        assert!(matches!(
            adapter.refresh(&backend()).await,
            Lookup::Unavailable
        ));
        let after: i64 = sqlx::query_scalar("SELECT count(*) FROM public.visitor_salt")
            .fetch_one(live.admin())
            .await
            .expect("salt count");
        assert_eq!(before, after, "refused adapter creates no salts");
        let restarted = PgControl::new(live.pool.clone(), live.pool.clone(), 1);
        assert_eq!(restarted.ensure_salt_storage().await, Ok(()));
    }
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/ci.sh --only integration"]
async fn a_load_cut_off_by_its_deadline_leaves_the_pool_usable() {
    let live = Live::new("Europe/Berlin").await;
    // One connection: a session the cut-off load spoiled would be the only one.
    let pool = live.world.login_pool("cp_ingest", 1).await;
    let core = ControlCore::new(
        loader(pool),
        open_budget_source(),
        ManualClock::real(),
        LIMITS,
    );
    assert!(matches!(core.refresh(&public()).await, Lookup::Resolved(_)));
    let mut holder = live.world.admin_session().await;
    sqlx::raw_sql("BEGIN; LOCK TABLE public.public_identifier IN ACCESS EXCLUSIVE MODE")
        .execute(&mut holder)
        .await
        .expect("lock");
    let started = Instant::now();
    // Loaded a moment ago, so the failed read is an expiry, not a cold miss.
    assert!(matches!(core.refresh(&public()).await, Lookup::Expired));
    let took = started.elapsed();
    // Refused at its deadline, not hanging on the lock.
    assert!(
        took >= LOAD_DEADLINE - Duration::from_millis(20),
        "{took:?}"
    );
    assert!(took < Duration::from_secs(5), "{took:?}");
    sqlx::raw_sql("ROLLBACK")
        .execute(&mut holder)
        .await
        .expect("unlock");
    // sqlx finishes reading the abandoned statement before the connection
    // serves again: each key loads within the common limit.
    for credential in [public(), backend()] {
        let loaded = eventually(|| async {
            matches!(core.refresh(&credential).await, Lookup::Resolved(_)).then_some(())
        })
        .await;
        assert!(loaded.is_some(), "the pool serves again");
    }
}

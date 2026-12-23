//! The adapter on a real PostgreSQL: [`PgLoader`] under the real `cp_ingest`
//! LOGIN, in a copy of the migrated template of the salt rotator fixture.
//! The budget source is a fake (the journal is another cluster), the UTC
//! clock is set by hand. Not `tokio::time::pause()`: with real I/O the paused
//! clock jumps over every deadline while a query is in flight.
//!
//! Run by the `integration` step of CI (`--run-ignored ignored-only`) with
//! the cluster superuser in `METRILARK__CONTROL_DB__*`.
mod bounds;
mod deletion;
mod diagnostic_http;
mod effects;
mod instances;
mod loader;
mod seed;
mod timezone;

use super::super::PgLoader;
use super::super::engine::ControlCore;
use super::super::source::UtcClock;
use super::fakes::{FakeBudget, LIMITS, open_budget_source};
use crate::http::{ControlPlane, Credential, KeyChannel, Lookup, Resolved};
use crate::journal::{EnvKind, VisitorSalt};
use crate::salt::tests::fixture::World;
use chrono::{DateTime, NaiveDate, Utc};
use secrecy::{ExposeSecret, SecretString};
use seed::{BACKEND, PUBLIC, Seed};
use sqlx::PgPool;
use std::sync::{Arc, Mutex};

/// A UTC clock that moves only when a test sets it.
#[derive(Clone, Debug)]
struct ManualClock(Arc<Mutex<DateTime<Utc>>>);

impl ManualClock {
    fn at(at: DateTime<Utc>) -> Self {
        Self(Arc::new(Mutex::new(at)))
    }
    fn real() -> Self {
        Self::at(Utc::now())
    }
    fn set(&self, at: DateTime<Utc>) {
        *self.0.lock().expect("clock") = at;
    }
    fn now(&self) -> DateTime<Utc> {
        *self.0.lock().expect("clock")
    }
}

impl UtcClock for ManualClock {
    fn now(&self) -> DateTime<Utc> {
        ManualClock::now(self)
    }
}

type LiveCore = ControlCore<PgLoader, Arc<FakeBudget>, ManualClock>;

/// One test database, seeded, and a `cp_ingest` pool into it.
struct Live {
    world: World,
    pool: PgPool,
    seed: Seed,
}

impl Live {
    async fn new(timezone: &str) -> Self {
        let world = World::new().await;
        let seed = seed::seed(&world.admin, timezone).await;
        let pool = world.login_pool("cp_ingest", 4).await;
        Self { world, pool, seed }
    }

    fn admin(&self) -> &PgPool {
        &self.world.admin
    }

    fn loader(&self) -> PgLoader {
        loader(self.pool.clone())
    }

    /// One adapter instance: its own caches, the shared database.
    fn core(&self, clock: &ManualClock) -> LiveCore {
        let budget = open_budget_source();
        let mut snapshot = super::fakes::open_budget();
        snapshot.written_at = clock.now();
        for env_kind in [1, 2] {
            for source_class in [1, 2] {
                for bill_class in [1, 2, 3] {
                    snapshot.quota.insert(
                        crate::journal_pg::QuotaCell {
                            organization_id: self.seed.organization,
                            env_kind,
                            source_class,
                            bill_class,
                        },
                        crate::journal_pg::QuotaCount {
                            window_start: self.seed.trial_started_at,
                            count: 0,
                        },
                    );
                }
            }
        }
        budget.set(super::super::source::BudgetRead::snapshot(snapshot));
        ControlCore::new(self.loader(), budget, clock.clone(), LIMITS)
            .with_local_delta(crate::journal_pg::LocalDelta::default())
    }
}

fn loader(pool: PgPool) -> PgLoader {
    PgLoader {
        pool,
        current_kid: 1,
        salt_storage: Arc::new(super::super::salt_storage::SaltStorage::default()),
    }
}

fn public() -> Credential {
    credential(KeyChannel::Public, PUBLIC)
}

fn backend() -> Credential {
    credential(KeyChannel::Backend, BACKEND)
}

fn credential(channel: KeyChannel, secret: &str) -> Credential {
    Credential::new(
        channel,
        EnvKind::Production,
        SecretString::from(secret.to_owned()),
    )
}

fn resolved(lookup: Lookup) -> Resolved {
    match lookup {
        Lookup::Resolved(resolved) => resolved,
        other => panic!("expected a record, got {other:?}"),
    }
}

/// Past both caches: what primary says now.
async fn primary(core: &LiveCore, credential: &Credential) -> Resolved {
    resolved(core.refresh(credential).await)
}

fn salt(record: &Resolved, zone: chrono_tz::Tz, date: NaiveDate) -> Option<&VisitorSalt> {
    record
        .context
        .salts
        .iter()
        .find(|salt| salt.timezone == zone && salt.analytic_date == date)
}

fn salt_bytes(salt: &VisitorSalt) -> Vec<u8> {
    salt.bytes.expose_secret().to_vec()
}

/// Runs one statement as the superuser, for seeding and changes under test.
async fn admin_exec(admin: &PgPool, sql: &str) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(admin)
        .await
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

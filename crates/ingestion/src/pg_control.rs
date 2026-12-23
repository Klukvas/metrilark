//! Primary control-plane adapter for `POST /v1/events`.
//!
//! [`PgControl`] is the I/O-free core of `engine` over two thin PostgreSQL
//! readers: [`PgLoader`] reads one record from the views and columns granted
//! to `cp_ingest` (every control-plane SQL literal lives in this file, as the
//! registry `scripts/ci/cp_auth_queries.json` requires), and [`PgBudget`]
//! reads the journal budget snapshot. Caches, TTLs, stale-if-error,
//! background refresh and the budget verdict belong to the core.
//! `backend_key_touch` is sent by the `touch` core after an authorized
//! request ([`ControlPlane::key_used`]), never on the ACK path.
mod background;
mod budget;
mod cache;
mod counter;
mod engine;
mod last_load;
mod lifetime;
mod quota;

pub use last_load::{LastLoad, within_stale_horizon};
pub use quota::QuotaCheck;
#[cfg(feature = "test-hooks")]
pub use source::set_control_clock;
mod rows;
mod salt_storage;
mod source;
#[cfg(test)]
mod tests;
mod touch;
mod unpublished;
mod verdict;

use crate::http::{
    ControlPlane, Credential, DiagnosticBindingMismatch, DiagnosticLookup, DiagnosticOutcome,
    DiagnosticReserve, DiagnosticTokenStatus, KeyChannel, Lookup, Resolved,
};
use crate::journal::AuthorizedTenant;
use crate::journal_pg::read_budget_snapshot;
use chrono::{DateTime, NaiveDate, Utc};
use rows::{EnvironmentRow, KeyRow, Parts, Plan, ProjectRow, unreadable};
use salt_storage::{SaltSource, SaltStorage, load_salts};
use secrecy::ExposeSecret;
use sha2::{Digest, Sha256};
use source::{BudgetRead, BudgetSource, LoadError, LoadProgress, RecordLoader, SystemClock};
use sqlx::PgPool;
use sqlx::Row as _;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::sync::Arc;
use tokio::time::Instant;
use touch::{KeyTouches, TouchFailed, TouchSender};
use uuid::Uuid;

pub struct PgControl {
    core: engine::ControlCore<PgLoader, PgBudget, SystemClock>,
    touches: KeyTouches<PgTouch>,
    pool: PgPool,
    salt_storage: Arc<SaltStorage>,
}

impl std::fmt::Debug for PgControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PgControl([redacted])")
    }
}

impl PgControl {
    /// Share this instance's committed rows with its journal writer.
    pub fn with_local_delta(mut self, delta: crate::journal_pg::LocalDelta) -> Self {
        self.core = self.core.with_local_delta(delta);
        self
    }

    /// Share admission's refusals for lack of quota rows with this
    /// instance's budget sampler ([`crate::budget_sampler::QuotaRows::with_unpublished`]).
    pub fn with_unpublished_organizations(
        mut self,
        unpublished: Arc<crate::budget_sampler::UnpublishedOrganizations>,
    ) -> Self {
        self.core = self.core.with_unpublished(unpublished);
        self
    }
    #[cfg(feature = "test-hooks")]
    pub const MIN_READ_FOR_TEST: std::time::Duration = engine::MIN_READ;

    /// Time one real record load without the record cache, budget or HTTP.
    /// Available only to the assembled-stack test build, never production.
    #[cfg(feature = "test-hooks")]
    pub async fn load_record_for_test(
        &self,
        channel: KeyChannel,
        environment: crate::journal::EnvKind,
        secret: &str,
    ) -> Result<(Resolved, std::time::Duration), String> {
        let credential = Credential::new(channel, environment, secret.to_owned().into());
        self.core
            .load_record_for_test(&credential)
            .await
            .map_err(|error| format!("control-plane record load failed: {error:?}"))
    }

    /// Load limits follow the size of `pool` ([`engine::LoadLimits::of_pool`]).
    /// Window quota admission stays closed until `with_local_delta` attaches
    /// the journal writer's committed-row overlay.
    pub fn new(pool: PgPool, journal: PgPool, current_kid: u8) -> Self {
        let limits = engine::LoadLimits::of_pool(pool.options().get_max_connections());
        let salt_storage = Arc::new(SaltStorage::default());
        Self {
            pool: pool.clone(),
            salt_storage: salt_storage.clone(),
            touches: KeyTouches::new(PgTouch::new(&pool)),
            core: engine::ControlCore::new(
                PgLoader {
                    pool,
                    current_kid,
                    salt_storage,
                },
                PgBudget::new(&journal),
                SystemClock,
                limits,
            ),
        }
    }

    /// Verify this adapter's pool once; unavailable catalog reads can be retried.
    pub async fn ensure_salt_storage(&self) -> Result<(), SaltStorageError> {
        self.salt_storage
            .ensure(|| verify_salt_storage(&self.pool))
            .await
    }

    /// The newest successful record load of this adapter, by any path.
    pub fn last_load(&self) -> Arc<LastLoad> {
        self.core.last_load()
    }

    pub fn salt_storage_confirmed(&self) -> bool {
        self.salt_storage.confirmed()
    }

    pub fn salt_storage_refusal(&self) -> Option<SaltStorageError> {
        self.salt_storage.refusal()
    }
}

impl ControlPlane for PgControl {
    fn recheck_admission(&self, resolved: Resolved) -> (Resolved, crate::admission::Snapshot) {
        self.core.recheck_admission(resolved)
    }

    fn attach_rate_limits(&self, rates: std::sync::Weak<crate::admission::RateLimits>) {
        self.core.attach_rate_limits(rates);
    }

    fn admission_snapshot(&self) -> crate::admission::Snapshot {
        self.core.admission_snapshot()
    }

    async fn diagnostic_token_lookup(
        &self,
        digest: [u8; 32],
        tenant: &AuthorizedTenant,
    ) -> DiagnosticLookup {
        match diagnostic_token_lookup(&self.pool, &digest, tenant).await {
            Ok(result) => result,
            Err(_) => DiagnosticLookup::Unavailable,
        }
    }

    async fn diagnostic_token_reserve(
        &self,
        token_id: Uuid,
        tenant: &AuthorizedTenant,
        event_tag: [u8; 8],
    ) -> DiagnosticReserve {
        match diagnostic_token_reserve(&self.pool, token_id, tenant, &event_tag).await {
            Ok(result) => result,
            Err(_) => DiagnosticReserve::Unavailable,
        }
    }

    fn diagnostic_token_outcome(
        &self,
        token_id: Uuid,
        project_id: Uuid,
        outcome: DiagnosticOutcome,
    ) {
        let pool = self.pool.clone();
        tokio::spawn(async move {
            let _ = diagnostic_token_outcome(&pool, token_id, project_id, outcome).await;
        });
    }

    async fn lookup(&self, credential: &Credential) -> Lookup {
        if self.salt_storage.refusal().is_some() {
            return Lookup::Unavailable;
        }
        let lookup = self.core.lookup(credential).await;
        if self.salt_storage.refusal().is_some() {
            Lookup::Unavailable
        } else {
            lookup
        }
    }

    async fn lookup_gated(
        &self,
        credential: &Credential,
        gate: &crate::admission::PublicIdGate,
    ) -> Lookup {
        if self.salt_storage.refusal().is_some() {
            return Lookup::Unavailable;
        }
        let lookup = self.core.lookup_gated(credential, gate).await;
        if self.salt_storage.refusal().is_some() {
            Lookup::Unavailable
        } else {
            lookup
        }
    }

    async fn refresh(&self, credential: &Credential) -> Lookup {
        if self.salt_storage.refusal().is_some() {
            return Lookup::Unavailable;
        }
        let lookup = self.core.refresh(credential).await;
        if self.salt_storage.refusal().is_some() {
            Lookup::Unavailable
        } else {
            lookup
        }
    }

    fn now(&self) -> DateTime<Utc> {
        self.core.now()
    }

    fn key_used(&self, resolved: &Resolved, from_browser: bool) {
        if resolved.key_channel == KeyChannel::Backend {
            self.touches.used(resolved.key_id, from_browser);
        }
    }
}

/// Waiting for the stamp connection, its opening (TCP and SCRAM) included.
/// Inside the 5 s the `touch` core allows one send.
const TOUCH_ACQUIRE: std::time::Duration = std::time::Duration::from_secs(2);
/// Suffix of the stamp connection's `application_name`, to tell it apart in
/// `pg_stat_activity`.
const TOUCH_APPLICATION_SUFFIX: &str = "-key-stamp";

/// Sends one stamp; the `touch` core owns timing, timeout and retry.
///
/// Its own lazy pool of one connection to the same server: a send abandoned
/// at its timeout (a locked key row, a slow COMMIT) keeps its connection until
/// the server answers, and on the record loader's pool such sends would drain
/// the connections that key lookups on the ACK path need. Here a stuck stamp
/// only makes the next stamps fail to acquire and be skipped. So an instance
/// holds up to `max_connections + 1` connections to the control plane.
struct PgTouch {
    pool: PgPool,
}

impl PgTouch {
    fn new(loader: &PgPool) -> Self {
        let options: PgConnectOptions = loader.connect_options().as_ref().clone();
        let name = format!(
            "{}{TOUCH_APPLICATION_SUFFIX}",
            options.get_application_name().unwrap_or("metrilark-ingest")
        );
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .min_connections(0)
            .acquire_timeout(TOUCH_ACQUIRE)
            .connect_lazy_with(options.application_name(&name));
        Self { pool }
    }
}

impl TouchSender for PgTouch {
    async fn send(&self, key_id: Uuid, from_browser: bool) -> Result<(), TouchFailed> {
        sqlx::query("/*cp:ingest_key_touch*/ SELECT public.backend_key_touch($1,$2)")
            .bind(key_id)
            .bind(from_browser)
            .execute(&self.pool)
            .await
            .map(|_| ())
            .map_err(|_| TouchFailed)
    }
}

struct PgBudget {
    journal: PgPool,
}

impl PgBudget {
    fn new(writer: &PgPool) -> Self {
        let options = writer.connect_options().as_ref().clone();
        let name = format!(
            "{}-budget",
            options.get_application_name().unwrap_or("metrilark-ingest")
        );
        // An abandoned read can hold its connection until the backend replies;
        // budget freshness must not wait behind a saturated writer pool.
        let journal = PgPoolOptions::new()
            .max_connections(1)
            .min_connections(0)
            .acquire_timeout(writer.options().get_acquire_timeout())
            .connect_lazy_with(options.application_name(&name));
        Self { journal }
    }
}

impl BudgetSource for PgBudget {
    async fn read(&self) -> BudgetRead {
        match read_budget_snapshot(&self.journal).await {
            Ok(Some(snapshot)) => BudgetRead::snapshot(snapshot),
            Ok(None) => BudgetRead::NoGlobalRow,
            Err(_) => BudgetRead::Failed,
        }
    }
}

struct PgLoader {
    pool: PgPool,
    current_kid: u8,
    salt_storage: Arc<SaltStorage>,
}

impl RecordLoader for PgLoader {
    async fn load(
        &self,
        credential: &Credential,
        sent: Instant,
        sent_utc: DateTime<Utc>,
        progress: &LoadProgress,
    ) -> Result<Resolved, LoadError> {
        if self.salt_storage.refusal().is_some() {
            return Err(LoadError::Unavailable);
        }
        let key = self.key(credential).await?;
        let environment = self.environment(key.environment).await?;
        // The key row exists but the prefix names the other environment: as
        // definite an answer as a missing row.
        if environment.kind != credential.environment {
            return Err(LoadError::Unknown);
        }
        let project = self.project(environment.project_id, &environment).await?;
        progress.plan();
        let plan = self.plan(project.organization_id, sent_utc).await?;
        progress.record();
        // A project outside `active` answers 410 before any event is read:
        // a purged one has no zone left to key salts by (2-29).
        let salts = match &project.timezone {
            Some(timezone) => {
                load_salts(&self.salt_storage, &PgSalts(&self.pool), timezone, sent_utc).await?
            }
            None => Vec::new(),
        };
        let parts = Parts {
            key,
            environment,
            project,
            plan,
            salts,
            current_kid: self.current_kid,
        };
        Ok(rows::record(parts, credential, sent, sent_utc))
    }
}

impl PgLoader {
    async fn key(&self, credential: &Credential) -> Result<KeyRow, LoadError> {
        let secret = credential.expose_secret();
        let row = match credential.channel {
            KeyChannel::Public => sqlx::query("/*cp:ingest_public*/ SELECT id,environment_id,suspended_at,revoke_reason,rotated_at,valid_until FROM public.public_identifier WHERE value=$1 AND (revoked_at IS NULL OR revoke_reason IN ('project_deletion','organization_deletion')) AND (rotated_at IS NULL OR valid_until>now())")
                .bind(secret)
                .fetch_optional(&self.pool)
                .await,
            KeyChannel::Backend => sqlx::query("/*cp:ingest_backend*/ SELECT id,environment_id,suspended_at,revoke_reason,expires_at FROM public.backend_key WHERE secret_hash=$1 AND (revoked_at IS NULL OR revoke_reason IN ('project_deletion','organization_deletion')) AND (expires_at IS NULL OR expires_at>now())")
                .bind(Sha256::digest(secret.as_bytes()).as_slice())
                .fetch_optional(&self.pool)
                .await,
        }
        .map_err(unreadable)?
        .ok_or(LoadError::Unknown)?;
        KeyRow::read(&row, credential.channel)
    }

    /// A missing environment or project row under a live key is a broken
    /// control plane, not an unknown key: never negatively cached.
    async fn environment(&self, id: Uuid) -> Result<EnvironmentRow, LoadError> {
        let row = sqlx::query("/*cp:ingest_environment*/ SELECT id,project_id,kind,hostname_filter_enabled,ingest_paused_at FROM public.ingest_environment WHERE id=$1")
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .map_err(unreadable)?
            .ok_or(LoadError::Unavailable)?;
        EnvironmentRow::read(&row)
    }

    async fn project(
        &self,
        id: Uuid,
        environment: &EnvironmentRow,
    ) -> Result<ProjectRow, LoadError> {
        let row = sqlx::query("/*cp:ingest_project*/ SELECT project_id,organization_id,generation,lifecycle_state,timezone,timezone_next,timezone_switch_at,config_version,path_templates,property_policy,property_denylist,property_allowlist,deleted_property_keys,blocked_event_names,domains,timezone_floor_date,timezone_floor_day_start,timezone_effective_at FROM public.ingest_project WHERE project_id=$1")
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .map_err(unreadable)?
            .ok_or(LoadError::Unavailable)?;
        ProjectRow::read(&row, environment)
    }

    async fn plan(&self, organization: Uuid, now: DateTime<Utc>) -> Result<Plan, LoadError> {
        let rows = sqlx::query("/*cp:ingest_plan*/ SELECT organization_id,plan_kind,trial_eligible,organization_hold,version,effective_from,limits_effective_at,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit,window_start,window_end,last_window_start,window_credit,ingest_allowed_from,ingest_stops_at,domains FROM public.organization_plan_view WHERE organization_id=$1")
            .bind(organization)
            .fetch_all(&self.pool)
            .await
            .map_err(|_| LoadError::PlanUnavailable)?;
        Plan::read(&rows, now)
    }
}

/// SQL stays here for the control-plane query registry. The salt loader owns
/// the verification gate and is exercised with an effect-counting fake source.
struct PgSalts<'a>(&'a PgPool);

impl SaltSource for PgSalts<'_> {
    async fn verify(&self) -> Result<(), SaltStorageError> {
        verify_salt_storage(self.0).await
    }

    async fn fetch(&self, timezone: &str, date: NaiveDate) -> Result<Option<Vec<u8>>, LoadError> {
        let row = sqlx::query("/*cp:ingest_salt*/ SELECT local_date,salt FROM public.visitor_salt WHERE timezone=$1 AND local_date=$2")
            .bind(timezone)
            .bind(date)
            .fetch_optional(self.0)
            .await
            .map_err(unreadable)?;
        row.map(|row| row.try_get("salt").map_err(unreadable))
            .transpose()
    }

    async fn insert(&self, timezone: &str, date: NaiveDate) -> Result<(), LoadError> {
        sqlx::query("/*cp:ingest_salt_insert*/ INSERT INTO public.visitor_salt (timezone,local_date) VALUES ($1,$2) ON CONFLICT (timezone,local_date) DO NOTHING")
            .bind(timezone)
            .bind(date)
            .execute(self.0)
            .await
            .map_err(unreadable)?;
        Ok(())
    }
}

/// Why `visitor_salt` cannot be trusted with salts (ADR-0008 п. 5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaltStorageError {
    /// The table is LOGGED: salts would reach WAL, replicas and backups.
    NotUnlogged,
    /// No `public.visitor_salt` at all.
    Missing,
    /// The catalog could not be read.
    Unavailable,
}

/// Startup check of ingestion: `visitor_salt` must be UNLOGGED before any
/// salt is created through this pool.
pub async fn verify_salt_storage(pool: &PgPool) -> Result<(), SaltStorageError> {
    let row = sqlx::query("/*cp:ingest_salt_persistence*/ SELECT relpersistence FROM pg_catalog.pg_class WHERE relname=$1 AND relnamespace='public'::regnamespace")
        .bind("visitor_salt")
        .fetch_optional(pool)
        .await
        .map_err(|_| SaltStorageError::Unavailable)?
        .ok_or(SaltStorageError::Missing)?;
    // `"char"` decodes only as a single signed byte, as the rotator reads it.
    let persistence: i8 = row.try_get(0).map_err(|_| SaltStorageError::Unavailable)?;
    if crate::salt::unlogged_persistence(persistence) {
        Ok(())
    } else {
        Err(SaltStorageError::NotUnlogged)
    }
}

/// One `ingest_outcome_report` call inside an open `cp_ingest` transaction.
/// Composite codecs live in [`crate::budget_sampler::mirror_rows`] (closed
/// `sqlx::Type` exception); the SQL literal must stay in this file for the
/// `cp_auth_queries.json` inventory.
pub(crate) async fn ingest_outcome_report(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    instance_id: &str,
    hourly: &[crate::budget_sampler::mirror_rows::IngestOutcomeHourlyInput],
    last: &[crate::budget_sampler::mirror_rows::IngestOutcomeLastInput],
) -> Result<(), sqlx::Error> {
    sqlx::query("/*cp:ingest_outcome_report*/ SELECT public.ingest_outcome_report($1,$2::public.ingest_outcome_hourly_input[],$3::public.ingest_outcome_last_input[])")
        .bind(instance_id)
        .bind(hourly)
        .bind(last)
        .execute(&mut **transaction)
        .await
        .map(|_| ())
}

/// One `sdk_seen_report` call; returns the number of skipped input rows.
pub(crate) async fn sdk_seen_report(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    instance_id: &str,
    rows: &[crate::budget_sampler::mirror_rows::SdkSeenInput],
) -> Result<u32, sqlx::Error> {
    // Keep the sqlx::query("…") call on one line for cp_source_checks.
    #[rustfmt::skip]
    let row = sqlx::query("/*cp:sdk_seen_report*/ SELECT public.sdk_seen_report($1,$2::public.sdk_seen_input[])")
        .bind(instance_id)
        .bind(rows)
        .fetch_one(&mut **transaction)
        .await?;
    let skipped: i32 = row.try_get(0)?;
    Ok(u32::try_from(skipped.max(0)).unwrap_or(u32::MAX))
}

async fn diagnostic_token_lookup(
    pool: &PgPool,
    digest: &[u8; 32],
    tenant: &AuthorizedTenant,
) -> Result<DiagnosticLookup, sqlx::Error> {
    let row = sqlx::query("/*cp:diagnostic_token_lookup*/ SELECT token_id, status FROM public.diagnostic_token_lookup($1,$2,$3,$4)")
        .bind(digest.as_slice())
        .bind(tenant.project_id)
        .bind(tenant.environment_id)
        .bind(tenant.source_class.as_str())
        .fetch_one(pool)
        .await?;
    let token_id: Option<Uuid> = row.try_get(0)?;
    let status: String = row.try_get(1)?;
    Ok(match (token_id, status.as_str()) {
        (None, _) | (_, "unknown") => DiagnosticLookup::Unknown,
        (Some(token_id), "ok") => DiagnosticLookup::Found {
            token_id,
            status: DiagnosticTokenStatus::Ok,
        },
        (Some(token_id), "expired") => DiagnosticLookup::Found {
            token_id,
            status: DiagnosticTokenStatus::Expired,
        },
        (Some(token_id), "replaced") => DiagnosticLookup::Found {
            token_id,
            status: DiagnosticTokenStatus::Replaced,
        },
        (Some(token_id), "exhausted") => DiagnosticLookup::Found {
            token_id,
            status: DiagnosticTokenStatus::Exhausted,
        },
        (Some(token_id), "binding_mismatch") => DiagnosticLookup::Found {
            token_id,
            status: DiagnosticTokenStatus::BindingMismatch(DiagnosticBindingMismatch::Environment),
        },
        _ => DiagnosticLookup::Unavailable,
    })
}

async fn diagnostic_token_reserve(
    pool: &PgPool,
    token_id: Uuid,
    tenant: &AuthorizedTenant,
    event_tag: &[u8; 8],
) -> Result<DiagnosticReserve, sqlx::Error> {
    // Keep the sqlx::query("…") call on one line for cp_source_checks.
    #[rustfmt::skip]
    let row = sqlx::query("/*cp:diagnostic_token_reserve*/ SELECT public.diagnostic_token_reserve($1,$2,$3,$4,$5)")
        .bind(token_id)
        .bind(tenant.project_id)
        .bind(tenant.environment_id)
        .bind(tenant.source_class.as_str())
        .bind(event_tag.as_slice())
        .fetch_one(pool)
        .await?;
    let status: String = row.try_get(0)?;
    Ok(match status.as_str() {
        "ok" => DiagnosticReserve::Ok,
        "unknown" => DiagnosticReserve::Unknown,
        "expired" => DiagnosticReserve::Expired,
        "replaced" => DiagnosticReserve::Replaced,
        "exhausted" => DiagnosticReserve::Exhausted,
        "binding_mismatch" => DiagnosticReserve::BindingMismatch,
        _ => DiagnosticReserve::Unavailable,
    })
}

async fn diagnostic_token_outcome(
    pool: &PgPool,
    token_id: Uuid,
    project_id: Uuid,
    outcome: DiagnosticOutcome,
) -> Result<(), sqlx::Error> {
    sqlx::query("/*cp:diagnostic_token_outcome*/ SELECT public.diagnostic_token_outcome($1,$2,$3)")
        .bind(token_id)
        .bind(project_id)
        .bind(outcome.as_str())
        .execute(pool)
        .await
        .map(|_| ())
}

#[cfg(test)]
mod pool_tests {
    use super::*;

    #[tokio::test]
    async fn budget_reads_own_one_lazy_connection_independent_of_the_writer() {
        let writer = PgPoolOptions::new()
            .max_connections(16)
            .connect_lazy_with(PgConnectOptions::new().application_name("writer-test"));
        let budget = PgBudget::new(&writer);
        assert_eq!(budget.journal.options().get_max_connections(), 1);
        assert_eq!(budget.journal.size(), 0);
        assert_eq!(
            budget.journal.connect_options().get_application_name(),
            Some("writer-test-budget")
        );
        writer.close().await;
        assert!(!budget.journal.is_closed());
    }
}

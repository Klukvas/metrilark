//! Checks 4, 8 and 9 of `restore verify`: what the restored ClickHouse, the
//! journal and the exports bucket hold against the restored control plane.
//! Each reads under the login its reader was written for; one that does not
//! load leaves only its own checks unavailable.
use super::checked;
use crate::settings;
use chrono::{DateTime, SecondsFormat, Utc};
use metrilark_ops::restore::cp_failover::Failover;
use metrilark_ops::restore::cp_restore::RestoreReader;
use metrilark_ops::restore::verify::{
    self, FrozenExclusions, Outcome, RowSources, closed_for_every_project,
};
use metrilark_processing::deletion::ch::MaintClient;
use metrilark_processing::deletion::verify::journal::JournalMaint;
use metrilark_processing::registry::RegistrySnapshot;
use metrilark_storage::clickhouse::{self, AnalyticsHttp};
use metrilark_storage::export_store::{S3ExportSettings, S3ExportStore};
use metrilark_storage::postgres;
use uuid::Uuid;

pub(super) struct DataOutcomes {
    pub registry_rows: Outcome,
    pub agg_day: Outcome,
    pub frozen_day_digest: Outcome,
}

/// The seed is the restore's start, so a rerun of the same restore samples
/// the same days and a mismatch can be looked at again.
pub(super) async fn run(
    failover: &Failover,
    restore: Result<&RestoreReader, &'static str>,
    builder: Result<&AnalyticsHttp, &'static str>,
    since: DateTime<Utc>,
) -> DataOutcomes {
    let registry = failover.registry_snapshot().await;
    let registry = registry.as_ref().map_err(|code| *code);
    let projects = organization_projects(failover, registry).await;
    let projects = projects.as_deref().map_err(|code| *code);
    let seed = since.to_rfc3339_opts(SecondsFormat::Secs, true);
    DataOutcomes {
        registry_rows: checked(registry_rows(registry, projects, restore).await),
        agg_day: checked(agg_day(registry, restore, builder, &seed, since).await),
        frozen_day_digest: checked(
            frozen_day_digest(registry, projects, restore, builder, &seed).await,
        ),
    }
}

pub(super) fn builder_client() -> Result<AnalyticsHttp, &'static str> {
    let settings = settings::load_clickhouse_builder()?;
    clickhouse::client_with_timeouts_named(&settings, "clickhouse_builder", None)
        .map_err(|_| "clickhouse_builder_credentials_invalid")
}

/// `(project, organization)` of the control plane's projects of the
/// registry's organizations.
async fn organization_projects(
    failover: &Failover,
    registry: Result<&RegistrySnapshot, &'static str>,
) -> Result<Vec<(Uuid, Uuid)>, &'static str> {
    let organizations: Vec<Uuid> = registry?.organizations.iter().copied().collect();
    failover
        .organization_projects(&organizations)
        .await
        .map_err(|error| error.0)
}

/// Check 4 under ClickHouse `maint`, `journal_maint` and the exports bucket,
/// as the deletion verifier counts.
async fn registry_rows(
    registry: Result<&RegistrySnapshot, &'static str>,
    organization_projects: Result<&[(Uuid, Uuid)], &'static str>,
    restore: Result<&RestoreReader, &'static str>,
) -> Result<Outcome, &'static str> {
    let (registry, organization_projects) = (registry?, organization_projects?);
    let environments = restore?.environments().await.map_err(|error| error.0)?;
    let maint = settings::load_clickhouse_maint()?;
    let maint = clickhouse::client_with_timeouts_named(&maint, "clickhouse_maint", None)
        .map_err(|_| "clickhouse_maint_credentials_invalid")?;
    let exports = exports_bucket()?;
    let journal = settings::load_journal_maint()?;
    let journal = postgres::lazy_pool(&journal, "journal_maint_db")
        .map_err(|_| "journal_maint_credentials_invalid")?;
    let journal_rows = JournalMaint::new(journal.clone());
    let sources = RowSources {
        maint: &MaintClient::new(maint),
        journal: &journal_rows,
        exports: &exports,
        environments: &environments,
        organization_projects,
    };
    let outcome = verify::run_registry_rows(&sources, registry).await;
    journal.close().await;
    Ok(outcome)
}

/// The bucket and keys of the worker's janitor and the API's export job;
/// check 4 only lists it.
fn exports_bucket() -> Result<S3ExportStore, &'static str> {
    let (config, env) = settings::load_exports()?;
    config
        .validate(env)
        .map_err(|_| "exports_configuration_invalid")?;
    S3ExportStore::new(S3ExportSettings {
        endpoint: config.endpoint.clone(),
        bucket: config.bucket.clone(),
        region: config.region.clone(),
        path_style: config.path_style,
        access_key_id: config
            .access_key_id
            .resolve("exports.access_key_id", env)
            .map_err(|_| "exports_access_key_id")?,
        secret_access_key: config
            .secret_access_key
            .resolve("exports.secret_access_key", env)
            .map_err(|_| "exports_secret_access_key")?,
        env,
    })
    .map_err(|_| "exports_client")
}

/// Check 8 on days every project had closed before the restore started:
/// later days may still be waiting for the builder.
async fn agg_day(
    registry: Result<&RegistrySnapshot, &'static str>,
    restore: Result<&RestoreReader, &'static str>,
    builder: Result<&AnalyticsHttp, &'static str>,
    seed: &str,
    since: DateTime<Utc>,
) -> Result<Outcome, &'static str> {
    let (registry, restore, builder) = (registry?, restore?, builder?);
    let last_closed = closed_for_every_project(since).ok_or("agg_day_no_closed_day")?;
    Ok(verify::run_agg_day(builder, restore, registry, seed, last_closed).await)
}

/// Check 9 away from the floors and the registry's projects, whose rows the
/// restore may rightly have dropped.
async fn frozen_day_digest(
    registry: Result<&RegistrySnapshot, &'static str>,
    organization_projects: Result<&[(Uuid, Uuid)], &'static str>,
    restore: Result<&RestoreReader, &'static str>,
    builder: Result<&AnalyticsHttp, &'static str>,
    seed: &str,
) -> Result<Outcome, &'static str> {
    let (registry, restore, builder) = (registry?, restore?, builder?);
    let floors = restore.floors().await.map_err(|error| error.0)?;
    let exclusions = FrozenExclusions::new(registry, organization_projects?, &floors);
    Ok(verify::run_frozen_day_digest(builder, restore, seed, &exclusions).await)
}

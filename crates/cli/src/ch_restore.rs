//! `metrilark ch restore …` (ADR-0006 §10; 4-07 S21): the steps that need
//! only ClickHouse and the control plane. The copy is loaded by
//! `scripts/backup/ch_restore_load.sh` (step 2); the checkpoint, lost tail
//! and rebuild steps need the post-promotion cut and the leader lock and run
//! inside `restore run` (S23) from `metrilark_ops::restore::clickhouse`.
use crate::{output, settings};
use metrilark_core::config::{ClickHouseSettings, PostgresSettings};
use metrilark_core::telemetry::{self, LogFormat};
use metrilark_ops::restore::clickhouse::gaps::{self, Break};
use metrilark_ops::restore::clickhouse::registry_pass::{
    PassLimits, PassOutcome, full_registry_pass,
};
use metrilark_ops::restore::clickhouse::{ChRestoreError, floors};
use metrilark_ops::restore::cp_restore::ch_steps;
use metrilark_processing::deletion::ch::MaintClient;
use metrilark_processing::registry::{RegistrySnapshot, load_snapshot};
use metrilark_storage::{clickhouse, postgres};

fn runtime() -> Result<tokio::runtime::Runtime, &'static str> {
    telemetry::init(LogFormat::Json).map_err(|_| "telemetry_initialization_failed")?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "runtime_initialization_failed")
}

pub(crate) fn code(error: ChRestoreError) -> &'static str {
    tracing::error!(target: "metrilark_cli::ch_restore", code = error.code(), %error, "ch restore step failed");
    error.code()
}

/// Step 3: the whole registry under `maint`, read by `cp_failover`.
pub fn registry() -> Result<(), &'static str> {
    let failover = settings::load_failover()?;
    let maint = settings::load_clickhouse_maint()?;
    let outcome = runtime()?.block_on(async {
        let pool = postgres::lazy_pool(&failover, "failover_db")
            .map_err(|_| "failover_credentials_invalid")?;
        let registry = load_snapshot(&pool)
            .await
            .map_err(|_| "ch_restore_registry_read")?;
        pool.close().await;
        registry_pass(&maint, &registry).await
    })?;
    output(&format!(
        "ch restore registry: clean mutations={} rounds={} rebuild_days={}\n",
        outcome.mutations,
        outcome.rounds,
        outcome.rebuild.len()
    ))
}

/// The pass over a registry already read; `restore run` step 12 shares it.
pub(crate) async fn registry_pass(
    maint: &ClickHouseSettings,
    registry: &RegistrySnapshot,
) -> Result<PassOutcome, &'static str> {
    let client = clickhouse::client_with_timeouts_named(maint, "clickhouse_maint", None)
        .map_err(|_| "clickhouse_maint_credentials_invalid")?;
    full_registry_pass(&MaintClient::new(client), registry, PassLimits::default())
        .await
        .map_err(code)
}

/// ADR-0008 п. 14 step 13: both floors under `cp_restore`, then the staging
/// floor marked unknown under `metrilark`.
pub fn floors() -> Result<(), &'static str> {
    let restore = settings::load_restore()?;
    let admin = settings::load_clickhouse()?;
    let (projects, updated) = runtime()?.block_on(floors_work(&restore, &admin))?;
    output(&format!(
        "ch restore floors: projects={projects} updated={updated} staging_floor=unknown\n"
    ))
}

/// `(projects with a floor in ClickHouse, rows updated)`; `restore run`
/// step 13 shares it.
pub(crate) async fn floors_work(
    restore: &PostgresSettings,
    admin: &ClickHouseSettings,
) -> Result<(usize, u64), &'static str> {
    let client =
        clickhouse::client(admin).map_err(|_| "clickhouse_migration_credentials_invalid")?;
    let actual = floors::actual_floors(&client).await.map_err(code)?;
    let pool =
        postgres::lazy_pool(restore, "restore_db").map_err(|_| "restore_credentials_invalid")?;
    let updated = ch_steps::write_floors(&pool, &actual)
        .await
        .map_err(|error| error.0);
    pool.close().await;
    let updated = updated?;
    floors::mark_staging_floor_unknown(&client)
        .await
        .map_err(code)?;
    Ok((actual.len(), updated))
}

/// ADR-0008 п. 14 step 14 for one break the operator states.
pub fn gaps(from: &str, to: &str, reason: &str) -> Result<(), &'static str> {
    let gap = parse_break(from, to, reason)?;
    let restore = settings::load_restore()?;
    let admin = settings::load_clickhouse()?;
    let written = runtime()?.block_on(gaps_work(&restore, &admin, gap))?;
    output(&format!(
        "ch restore gaps {}: inserted={} existing={} unknown_environment={}\n",
        gap.reason.as_str(),
        written.inserted,
        written.existing,
        written.unknown_environment
    ))
}

/// The one break of a stated period; a reason the restore cannot name is a
/// usage error, so arguments fail before any login loads.
pub(crate) fn parse_break(from: &str, to: &str, reason: &str) -> Result<Break, &'static str> {
    Break::parse(from, to, reason).ok_or("invalid_arguments")
}

/// Every environment ClickHouse and the control plane know, one row each.
pub(crate) async fn gaps_work(
    restore: &PostgresSettings,
    admin: &ClickHouseSettings,
    gap: Break,
) -> Result<ch_steps::GapsWritten, &'static str> {
    let client =
        clickhouse::client(admin).map_err(|_| "clickhouse_migration_credentials_invalid")?;
    let mut environments = gaps::environments(&client).await.map_err(code)?;
    let pool =
        postgres::lazy_pool(restore, "restore_db").map_err(|_| "restore_credentials_invalid")?;
    let written = match ch_steps::environments(&pool).await {
        Ok(known) => {
            environments.extend(known);
            ch_steps::write_gaps(&pool, &gaps::gap_rows(&[gap], &environments)).await
        }
        Err(error) => Err(error),
    }
    .map_err(|error| error.0);
    pool.close().await;
    written
}

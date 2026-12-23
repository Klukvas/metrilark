//! `restore run --step 13` and `--step 14` (ADR-0008 п. 14, 4-07 S23b): the
//! floors and the `data_gaps` of `ch restore floors|gaps`, each with its
//! `restore.run` row under `cp_failover`. Both are idempotent: a floor takes
//! the same value again, a gap already recorded is counted as existing.
use super::only;
use crate::{ch_restore, failover, output, settings};
use metrilark_core::config::PostgresSettings;
use metrilark_core::telemetry::{self, LogFormat};
use metrilark_ops::restore::cp_failover::Failover;
use metrilark_storage::postgres;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::future::Future;

/// Step 13: both floors from the partitions ClickHouse holds, the staging
/// floor marked unknown.
pub(super) fn floors(flags: &BTreeMap<&str, &str>) -> Result<(), &'static str> {
    only(flags, &[])?;
    let (restore, admin) = (settings::load_restore()?, settings::load_clickhouse()?);
    let failover = settings::load_failover()?;
    telemetry::init(LogFormat::Json).map_err(|_| "telemetry_initialization_failed")?;
    let done = failover::block_on(recorded("13", &failover, json!({}), async {
        let (projects, updated) = ch_restore::floors_work(&restore, &admin).await?;
        Ok(json!({"projects": projects, "updated": updated, "staging_floor": "unknown"}))
    }))?;
    output(&format!(
        "restore step 13: projects={} updated={} staging_floor=unknown\n",
        done["projects"], done["updated"]
    ))
}

/// Step 14: one period the restore did not return, for every environment.
pub(super) fn gaps(flags: &BTreeMap<&str, &str>) -> Result<(), &'static str> {
    only(flags, &["from", "to", "reason"])?;
    let get = |name: &str| flags.get(name).copied().ok_or("invalid_arguments");
    let (from, to, reason) = (get("from")?, get("to")?, get("reason")?);
    let gap = ch_restore::parse_break(from, to, reason)?;
    let (restore, admin) = (settings::load_restore()?, settings::load_clickhouse()?);
    let failover = settings::load_failover()?;
    telemetry::init(LogFormat::Json).map_err(|_| "telemetry_initialization_failed")?;
    let target =
        json!({"reason":gap.reason.as_str(),"from":gap.from.to_rfc3339(),"to":gap.to.to_rfc3339()});
    let done = failover::block_on(recorded("14", &failover, target.clone(), async {
        let written = ch_restore::gaps_work(&restore, &admin, gap).await?;
        let mut done = target;
        done["inserted"] = json!(written.inserted);
        done["existing"] = json!(written.existing);
        done["unknown_environment"] = json!(written.unknown_environment);
        Ok(done)
    }))?;
    output(&format!(
        "restore step 14: reason={} inserted={} existing={} unknown_environment={}\n",
        done["reason"].as_str().unwrap_or_default(),
        done["inserted"],
        done["existing"],
        done["unknown_environment"]
    ))
}

/// The step's work, then its row: a failed step is on record with its code
/// too, and the work's own failure wins over a failed row.
async fn recorded(
    step: &'static str,
    failover_settings: &PostgresSettings,
    mut target: Value,
    work: impl Future<Output = Result<Value, &'static str>>,
) -> Result<Value, &'static str> {
    let pool = postgres::lazy_pool(failover_settings, "failover_db")
        .map_err(|_| "failover_credentials_invalid")?;
    let failover = Failover::new(pool);
    let guard = failover
        .begin_mutation(step, target.clone())
        .await
        .map_err(|_| "restore_step_record_failed")?;
    let result = work.await;
    let details = match &result {
        Ok(done) => json!({"complete": true, "done": done}),
        Err(code) => {
            target["complete"] = json!(false);
            target["code"] = json!(code);
            target
        }
    };
    let row = guard.finish(details).await;
    failover.close().await;
    let done = result?;
    row.map_err(|error| failover::failed(&error, "restore_step_record_failed"))?;
    Ok(done)
}

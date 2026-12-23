//! `metrilark restore verify --started-at <rfc3339> --pg <id> --ch <id>
//! --ledger <id>`: step 15 of ADR-0008 п. 14 (4-07 S23a). Each check reads
//! under its own login; a login that does not load makes its checks
//! unavailable instead of hiding the others. The report is one JSON line on
//! stdout and one `restore.run` row (step 15) under `cp_failover`; anything
//! short of ten passed checks exits `restore_incomplete`.
use super::{only, started_at};
use crate::{failover, output, settings};
use chrono::{DateTime, Utc};
use metrilark_core::telemetry::{self, LogFormat};
use metrilark_ops::backup::manifest::{Store, valid_backup_id};
use metrilark_ops::restore::cp_failover::Failover;
use metrilark_ops::restore::cp_failover::reconcile::VoidKey;
use metrilark_ops::restore::cp_restore::RestoreReader;
use metrilark_ops::restore::verify::ledger::replay_window::Observation;
use metrilark_ops::restore::verify::{self, Check, Outcome, Report, pending};
use metrilark_storage::backup_store::{S3Bucket, SINGLE_VERSION_STAND_KEY, VerifyHistory};
use metrilark_storage::clickhouse::AnalyticsHttp;
use metrilark_storage::lifecycle_copy::S3Copy;
use metrilark_storage::postgres;
use std::collections::BTreeMap;

mod data;
pub(super) mod registered;

/// The flag of each store's copy is its name.
const STORES: [Store; 3] = [Store::Pg, Store::Ch, Store::Ledger];

pub(super) fn command(flags: &BTreeMap<&str, &str>) -> Result<(), &'static str> {
    only(flags, &["started-at", "pg", "ch", "ledger"])?;
    let since = started_at(flags)?;
    let copies = copies(flags)?;
    telemetry::init(LogFormat::Json).map_err(|_| "telemetry_initialization_failed")?;
    let failover_settings = settings::load_failover()?;
    let (report, document, recorded) = failover::block_on(async move {
        let pool = postgres::lazy_pool(&failover_settings, "failover_db")
            .map_err(|_| "failover_credentials_invalid")?;
        let failover = Failover::new(pool);
        // A crash mid-check must not leave the previous pass in force.
        let (mut attempt, keys) = failover
            .begin_verify_with_export_keys(since)
            .await
            .map_err(|error| failover::failed(&error, "restore_verify_record_failed"))?;
        let report = Box::pin(run(&failover, since, &copies, keys, &mut attempt)).await;
        let mut document = report.to_json();
        document["started_at"] = serde_json::json!(since);
        let recorded = failover.record_verify(attempt, &mut document).await;
        failover.close().await;
        Ok((report, document, recorded))
    })?;
    if recorded.is_err() && report.verified() {
        return Err("restore_verify_record_failed");
    }
    let line = serde_json::to_string(&document).map_err(|_| "output_failed")?;
    output(&format!("{line}\n"))?;
    recorded.map_err(|error| failover::failed(&error, "restore_verify_record_failed"))?;
    if report.verified() {
        return Ok(());
    }
    tracing::warn!(
        target: "metrilark_cli::restore",
        code = "restore_incomplete",
        "restore verify found checks that did not pass"
    );
    Err("restore_incomplete")
}

fn copies(flags: &BTreeMap<&str, &str>) -> Result<Vec<(Store, String)>, &'static str> {
    STORES
        .into_iter()
        .filter_map(|store| flags.get(store.as_str()).map(|id| (store, *id)))
        .map(|(store, id)| {
            if valid_backup_id(id) {
                Ok((store, id.to_owned()))
            } else {
                Err("invalid_arguments")
            }
        })
        .collect()
}

// A confirmed position still needs independent hourly evidence.
async fn check_retained(
    failover: &Failover,
    attempt: &metrilark_ops::restore::cp_failover::verify::Attempt,
) -> Result<(), &'static str> {
    use metrilark_ops::host::recovery::{Endpoint, registered_readers};
    use metrilark_ops::restore::core::host_record::Slot;
    let settings = settings::load_retained_journal()?;
    // The test installation must not silently fall back to a position-only
    // check when the registered node is missing or unavailable.
    let readers = (std::env::var("METRILARK__ENV").as_deref() == Ok("test"))
        .then(registered_readers)
        .transpose()?;
    let journal = postgres::lazy_pool(&settings, "journal_failover_db")
        .map_err(|_| "journal_failover_credentials_invalid")?;
    let result = match readers {
        Some(nodes) => Box::pin(failover.check_retained_hours(
            attempt,
            &journal,
            Endpoint::Remote(&nodes, Slot::A),
        ))
        .await
        .map(drop),
        None => Box::pin(failover.check_retained_replay(attempt, &journal)).await,
    };
    journal.close().await;
    result.map_err(|_| "ledger_replay_unconfirmed")
}

/// The third check ran with the reservation, before the other reads.
async fn run(
    failover: &Failover,
    since: DateTime<Utc>,
    copies: &[(Store, String)],
    keys: Outcome,
    attempt: &mut metrilark_ops::restore::cp_failover::verify::Attempt,
) -> Report {
    let window = attempt.replay_window();
    let restore = restore_reader();
    let restore_ref = restore.as_ref().map_err(|code| *code);
    let builder = data::builder_client();
    let builder_ref = builder.as_ref().map_err(|code| *code);
    let observe = async || {
        let (restore, builder) = (restore_ref?, builder_ref?);
        let stream = settings::load_checkpoint_stream()?;
        let settings = settings::load_journal_failover()?;
        let journal = postgres::lazy_pool(&settings, "journal_failover_db")
            .map_err(|_| "journal_failover_credentials_invalid")?;
        let result = Box::pin(Observation::read(
            failover, &journal, restore, builder, &stream,
        ))
        .await;
        journal.close().await;
        result
    };
    let before = if let Some(window) = window {
        Some((window, Box::pin(observe()).await))
    } else {
        None
    };
    let data = data::run(failover, restore_ref, builder_ref, since).await;
    let copied = checked(copy_sha256(copies, attempt.replay_copy()).await);
    let mut outcomes = vec![
        (Check::CopySha256, copied),
        (Check::Salt, verify::run_salt(failover, since).await),
        (Check::ExportKeys, keys),
        (Check::RegistryRows, data.registry_rows),
        (
            Check::RegistrySeq,
            checked(registry_seq(restore_ref, failover).await),
        ),
        (
            Check::Epochs,
            checked(epochs(restore_ref, builder_ref).await),
        ),
        (Check::AggDay, data.agg_day),
        (Check::FrozenDayDigest, data.frozen_day_digest),
        (Check::Canary, checked(canary(builder_ref, since).await)),
    ];
    // Both sides of the comparison must belong to this reservation.
    let report = if let Some((window, first)) = before {
        let result = if outcomes.iter().all(|(_, result)| result.passed())
            && first.as_ref().is_ok_and(|v| window.check(v).is_ok())
        {
            Box::pin(registered::compare(failover, attempt)).await
        } else {
            Err("ledger_readers_unavailable")
        };
        let after = Box::pin(observe()).await;
        attempt.finish_ledger(first, after, result, outcomes)
    } else {
        let ledger = if attempt.replay_pending() {
            match Box::pin(check_retained(failover, attempt)).await {
                Err(code) => Outcome::Unavailable { code },
                Ok(()) => pending::ledger(),
            }
        } else {
            pending::ledger()
        };
        outcomes.push((Check::Ledger, ledger));
        Report::new(outcomes)
    };
    if let Ok(restore) = &restore {
        restore.close().await;
    }
    report
}

/// A login or client that does not load leaves its check unavailable.
fn checked(result: Result<Outcome, &'static str>) -> Outcome {
    result.unwrap_or_else(|code| Outcome::Unavailable { code })
}

fn restore_reader() -> Result<RestoreReader, &'static str> {
    let settings = settings::load_restore()?;
    postgres::lazy_pool(&settings, "restore_db")
        .map(RestoreReader::new)
        .map_err(|_| "restore_credentials_invalid")
}

async fn copy_sha256(
    copies: &[(Store, String)],
    replay: Option<&verify::ReplayCopy>,
) -> Result<Outcome, &'static str> {
    let given: Vec<Store> = copies.iter().map(|(store, _)| *store).collect();
    if let Some(missing) = verify::copies_not_given(&given) {
        return Ok(missing);
    }
    let names: Vec<String> = std::env::vars_os()
        .filter_map(|(name, _)| name.into_string().ok())
        .collect();
    let layout = source_layout(names.iter().map(String::as_str))?;
    let (evidence, source, env) = settings::load_backup_buckets()?;
    let stand = std::env::var_os(SINGLE_VERSION_STAND_KEY);
    let history =
        VerifyHistory::from_setting(stand.as_ref().map(|v| v.to_str().unwrap_or_default()), env)?;
    let evidence = S3Bucket::verify_evidence(&evidence, env, history)?;
    if layout == SourceLayout::Shared {
        let source = S3Bucket::verify_source(&source, env, history)?;
        return Ok(verify::run_copy_sha256_pinned(&evidence, |_| &source, copies, replay).await);
    }
    // A partial split is a configuration error. Never fill gaps from a
    // shared bucket, even when the object key happens to exist there.
    let load = |prefix| {
        let (source, _) = settings::load_bucket(prefix, SOURCE_INVALID)?;
        source.validate(env).map_err(|_| SOURCE_INVALID)?;
        S3Bucket::verify_source(&source, env, history)
    };
    let pg = load("METRILARK__BACKUP_SOURCE_PG")?;
    let ch = load("METRILARK__BACKUP_SOURCE_CH")?;
    let ledger = load("METRILARK__BACKUP_SOURCE_LEDGER")?;
    Ok(verify::run_copy_sha256_pinned(
        &evidence,
        |store| match store {
            Store::Pg => &pg,
            Store::Ch => &ch,
            Store::Ledger => &ledger,
        },
        copies,
        replay,
    )
    .await)
}

const SOURCE_INVALID: &str = "backup_source_configuration_invalid";
const SHARED_SOURCE: &str = "METRILARK__BACKUP_SOURCE__";
const SPLIT_SOURCE: &str = "METRILARK__BACKUP_SOURCE_";
const SPLIT_GROUPS: [&str; 3] = ["PG", "CH", "LEDGER"];

#[derive(Debug, PartialEq, Eq)]
enum SourceLayout {
    /// `METRILARK__BACKUP_SOURCE__*` holds every store's copy.
    Shared,
    /// `METRILARK__BACKUP_SOURCE_{PG,CH,LEDGER}__*`, one bucket per store.
    Split,
}

/// Decided from the variable names alone, before any value is read. A split
/// must name all three stores and nothing else; mixing it with the shared
/// bucket would let one store silently fall back to it.
fn source_layout<'a>(
    names: impl IntoIterator<Item = &'a str>,
) -> Result<SourceLayout, &'static str> {
    let mut shared = false;
    let mut groups = std::collections::BTreeSet::new();
    for name in names {
        if name.starts_with(SHARED_SOURCE) {
            shared = true;
        } else if let Some(rest) = name.strip_prefix(SPLIT_SOURCE) {
            let group = rest
                .split_once("__")
                .map(|(group, _)| group)
                .filter(|group| SPLIT_GROUPS.contains(group))
                .ok_or(SOURCE_INVALID)?;
            groups.insert(group);
        }
    }
    match (shared, groups.len()) {
        (_, 0) => Ok(SourceLayout::Shared),
        (false, count) if count == SPLIT_GROUPS.len() => Ok(SourceLayout::Split),
        _ => Err(SOURCE_INVALID),
    }
}

/// The registry copy through `METRILARK__LIFECYCLE_COPY__*`, as `registry
/// reconcile` reads it.
async fn registry_seq(
    restore: Result<&RestoreReader, &'static str>,
    failover: &Failover,
) -> Result<Outcome, &'static str> {
    let restore = restore?;
    let (copy, env) = settings::load_lifecycle_copy()?;
    let copy = S3Copy::from_config(&copy, env)?;
    Ok(verify::run_registry_seq(restore, failover, &copy, &VoidKey::compiled()).await)
}

/// The journal under its failover login, the newest ClickHouse checkpoint of
/// the worker's stream under `builder`: either missing leaves the check
/// unavailable, never passed on the rest.
async fn epochs(
    restore: Result<&RestoreReader, &'static str>,
    builder: Result<&AnalyticsHttp, &'static str>,
) -> Result<Outcome, &'static str> {
    let (restore, builder) = (restore?, builder?);
    let stream = settings::load_checkpoint_stream()?;
    let settings = settings::load_journal_failover()?;
    let journal = postgres::lazy_pool(&settings, "journal_failover_db")
        .map_err(|_| "journal_failover_credentials_invalid")?;
    let outcome = verify::run_epochs(&journal, restore, builder, &stream).await;
    journal.close().await;
    Ok(outcome)
}

/// Keep the reference window independent of the rows recovered from backup.
async fn canary(
    builder: Result<&AnalyticsHttp, &'static str>,
    since: DateTime<Utc>,
) -> Result<Outcome, &'static str> {
    let read = |key| std::env::var(key).map_err(|_| "canary_unconfigured");
    let probe = verify::Canary {
        project: read("METRILARK__RESTORE_CANARY__PROJECT_ID")?
            .parse()
            .map_err(|_| "canary_project_invalid")?,
        environment: read("METRILARK__RESTORE_CANARY__ENVIRONMENT_ID")?
            .parse()
            .map_err(|_| "canary_environment_invalid")?,
        started_at: read("METRILARK__RESTORE_CANARY__STARTED_AT")?
            .parse()
            .map_err(|_| "canary_start_invalid")?,
    };
    Ok(verify::run_canary(builder?, probe, since).await)
}

#[cfg(test)]
mod tests {
    use super::{SOURCE_INVALID, SourceLayout, source_layout};

    const SPLIT: [&str; 3] = [
        "METRILARK__BACKUP_SOURCE_PG__BUCKET",
        "METRILARK__BACKUP_SOURCE_CH__BUCKET",
        "METRILARK__BACKUP_SOURCE_LEDGER__BUCKET",
    ];

    #[test]
    fn a_shared_or_complete_split_source_is_accepted() {
        let shared = ["METRILARK__BACKUP_SOURCE__BUCKET", "METRILARK__ENV"];
        assert_eq!(source_layout(shared), Ok(SourceLayout::Shared));
        assert_eq!(source_layout([]), Ok(SourceLayout::Shared));
        assert_eq!(source_layout(SPLIT), Ok(SourceLayout::Split));
    }

    #[test]
    fn a_partial_split_source_is_refused() {
        let partial = [&SPLIT[..1], &SPLIT[..2], &SPLIT[1..]];
        for names in partial {
            assert_eq!(source_layout(names.iter().copied()), Err(SOURCE_INVALID));
        }
        let mixed = SPLIT
            .into_iter()
            .chain(["METRILARK__BACKUP_SOURCE__BUCKET"]);
        assert_eq!(source_layout(mixed), Err(SOURCE_INVALID));
        for stray in [
            "METRILARK__BACKUP_SOURCE_OTHER__BUCKET",
            "METRILARK__BACKUP_SOURCE_PG",
        ] {
            let names = SPLIT.into_iter().chain([stray]);
            assert_eq!(source_layout(names), Err(SOURCE_INVALID));
        }
    }
}

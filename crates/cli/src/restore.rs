//! `metrilark restore plan|status|run|verify|billing-reconcile` (ADR-0008 п. 14,
//! 4-07 S22, S23a).
//!
//! `restore plan` reads the done manifests of the evidence bucket.
//! `restore run --step <n>` runs one step under `cp_failover`, journal steps
//! under the journal's `failover`; every step is idempotent and leaves a
//! `restore.run` row. Steps 1, 3a, 5, 5a, 6, 10, 11a and 16 are S22; the
//! ClickHouse steps 12–14 are [`ch_run`] and [`ch_steps`] (S23b); the journal
//! recovery drill can resume individual stages of step 9 on registered
//! test nodes. Step 15, `restore verify`, is [`verify`]. Promotion or PITR
//! and the service stops in step 1 remain in the runbook.
use crate::{failover, output, settings};
use chrono::{DateTime, Duration, Utc};
use metrilark_ops::restore::cp_failover::RestoreMode;
use metrilark_ops::restore::journal::mirror;
use std::collections::BTreeMap;
use std::process::{Command, Stdio};

mod ch_run;
mod ch_steps;
mod plan;
mod verify;

/// Step 10 asks the provider about everything since this long before the
/// restore began (ADR-0008 п. 13).
const RECONCILE_LOOKBACK_HOURS: i64 = 24;
/// The API binary next to this one: the images ship both in /usr/local/bin.
const API_BINARY: &str = "api";

/// `restore <subcommand> ...`.
pub fn command(args: &[&str]) -> Result<(), &'static str> {
    match args {
        ["plan", rest @ ..] => plan::command(&flags(rest)?),
        [
            "status",
            "--step",
            "9",
            "--operation",
            operation,
            "--check-source",
        ] => {
            let id = crate::explicit_uuid(operation)?;
            failover::with_failover(|cp| async move {
                Box::pin(verify::registered::source_step(
                    verify::registered::SourceStep::Inspect,
                    &cp,
                    id,
                ))
                .await
            })?;
            output(&format!(
                "{}\n",
                serde_json::json!({"operation_id":id,"source_checked":true})
            ))
        }
        [
            "status",
            "--step",
            "9",
            "--operation",
            operation,
            "--check-hours",
        ] => {
            let id = crate::explicit_uuid(operation)?;
            let hours = failover::with_failover(|cp| async move {
                Box::pin(verify::registered::check_hours(&cp, id)).await
            })?;
            let report = serde_json::json!({"operation_id":id,"hours":hours});
            output(&format!("{report}\n"))
        }
        ["status", "--step", "9", "--operation", operation] => {
            let id = crate::explicit_uuid(operation)?;
            let progress = failover::with_failover(|cp| async move {
                cp.gap_status(id)
                    .await
                    .map_err(|error| failover::failed(&error, "restore_gap_status_unavailable"))
            })?;
            let line = serde_json::to_string(&progress).map_err(|_| "output_failed")?;
            output(&format!("{line}\n"))
        }
        [
            "run",
            "--step",
            "9",
            "--operation",
            operation,
            "--pin-archive",
        ] => {
            let id = crate::explicit_uuid(operation)?;
            failover::with_failover(|cp| async move {
                Box::pin(verify::registered::pin_archive(&cp, id)).await
            })?;
            let report = serde_json::json!({"operation_id":id,"archive_pinned":true});
            output(&format!("{report}\n"))
        }
        [
            "run",
            "--step",
            "9",
            "--operation",
            operation,
            "--collect-hours",
        ] => {
            let id = crate::explicit_uuid(operation)?;
            failover::with_failover(|cp| async move {
                Box::pin(verify::registered::collect_hours(&cp, id)).await
            })?;
            let report = serde_json::json!({"operation_id":id,"hours_collected":true});
            output(&format!("{report}\n"))
        }
        [
            "run",
            "--step",
            "9",
            "--operation",
            operation,
            mode @ ("--before-only" | "--load-only" | "--capture-only" | "--apply-only"),
        ] => {
            let id = crate::explicit_uuid(operation)?;
            let (action, stage) = match *mode {
                "--before-only" => (verify::registered::SourceStep::Before, "before"),
                "--capture-only" => (verify::registered::SourceStep::Capture, "captured"),
                "--apply-only" => (verify::registered::SourceStep::Apply, "applied"),
                "--load-only" => (verify::registered::SourceStep::Load, "loaded"),
                _ => return Err("invalid_arguments"),
            };
            failover::with_failover(|cp| async move {
                Box::pin(verify::registered::source_step(action, &cp, id)).await
            })?;
            output(&format!(
                "{}\n",
                serde_json::json!({"operation_id":id,"stage":stage})
            ))
        }
        ["run", "--step", step, rest @ ..] => run_step(step, &flags(rest)?),
        ["verify", rest @ ..] => verify::command(&flags(rest)?),
        ["billing-reconcile", "--since", since] => billing_reconcile(time(since)?),
        _ => Err("invalid_arguments"),
    }
}

fn time(text: &str) -> Result<DateTime<Utc>, &'static str> {
    DateTime::parse_from_rfc3339(text)
        .map(|time| time.with_timezone(&Utc))
        .map_err(|_| "invalid_arguments")
}

fn flags<'a>(args: &[&'a str]) -> Result<BTreeMap<&'a str, &'a str>, &'static str> {
    let mut flags = BTreeMap::new();
    for pair in args.chunks(2) {
        let [name, value] = pair else {
            return Err("invalid_arguments");
        };
        let name = name.strip_prefix("--").ok_or("invalid_arguments")?;
        if flags.insert(name, *value).is_some() {
            return Err("invalid_arguments");
        }
    }
    Ok(flags)
}

fn started_at(flags: &BTreeMap<&str, &str>) -> Result<DateTime<Utc>, &'static str> {
    time(flags.get("started-at").ok_or("invalid_arguments")?)
}

fn only(flags: &BTreeMap<&str, &str>, allowed: &[&str]) -> Result<(), &'static str> {
    if flags.keys().all(|name| allowed.contains(name)) {
        Ok(())
    } else {
        Err("invalid_arguments")
    }
}

fn run_step(step: &str, flags: &BTreeMap<&str, &str>) -> Result<(), &'static str> {
    match step {
        "1" => {
            only(flags, &["reason"])?;
            step_pause(flags.get("reason").ok_or("invalid_arguments")?)
        }
        "3a" => {
            only(flags, &[])?;
            step_salt_check()
        }
        "5" => {
            only(flags, &["started-at"])?;
            step_reapply(started_at(flags)?)
        }
        "5a" => {
            only(flags, &[])?;
            step_shred_keys()
        }
        "6" => {
            only(flags, &["started-at"])?;
            step_quarantine(started_at(flags)?)
        }
        "10" => {
            only(flags, &["started-at"])?;
            billing_reconcile(started_at(flags)? - Duration::hours(RECONCILE_LOOKBACK_HOURS))
        }
        "11a" => {
            only(flags, &["started-at", "mode"])?;
            let mode = RestoreMode::parse(flags.get("mode").ok_or("invalid_arguments")?)
                .ok_or("invalid_arguments")?;
            step_open_cabinet(mode, started_at(flags)?)
        }
        "16" => {
            only(flags, &["started-at"])?;
            step_release(started_at(flags)?)
        }
        "12" => ch_run::command(flags),
        "13" => ch_steps::floors(flags),
        "14" => ch_steps::gaps(flags),
        _ => Err("invalid_arguments"),
    }
}

/// Step 1: the control-plane pause rows, then the journal cleanup pause.
fn step_pause(reason: &str) -> Result<(), &'static str> {
    if reason.trim().is_empty() {
        return Err("invalid_arguments");
    }
    let paused = failover::with_failover(|failover| async move {
        failover
            .pause_for_restore(reason)
            .await
            .map_err(|e| failover::failed(&e, "restore_step_failed"))
    })?;
    let journal = journal_pause(Some(reason))?;
    output(&format!(
        "restore step 1: paused={} journal_maint_paused={journal}\n",
        paused.join(",")
    ))
}

/// Step 3a: the salt survived the restore, or the restore stops here.
fn step_salt_check() -> Result<(), &'static str> {
    failover::with_failover(|failover| async move {
        failover
            .salt_check()
            .await
            .map_err(|e| failover::failed(&e, e.0))
    })?;
    output("restore step 3a: salt check passed\n")
}

/// Step 5a: export keys of the restored base are shredded.
fn step_shred_keys() -> Result<(), &'static str> {
    let shredded = failover::with_failover(|failover| async move {
        failover
            .shred_keys()
            .await
            .map_err(|e| failover::failed(&e, "restore_step_failed"))
    })?;
    output(&format!(
        "restore step 5a: export keys shredded={shredded}\n"
    ))
}

/// Step 5. Confirmed deletions survive restore. Surface every organization
/// still waiting for an operator to assign its new owner.
fn step_reapply(started_at: DateTime<Utc>) -> Result<(), &'static str> {
    let outcome = failover::with_failover(|failover| async move {
        failover
            .reapply_accounts(started_at)
            .await
            .map_err(|e| failover::failed(&e, "restore_step_failed"))
    })?;
    output(&format!(
        "restore step 5: reapplied={} missing={} ownerless_organizations={}\n",
        outcome.reapplied,
        outcome.missing,
        outcome.ownerless_organizations.len()
    ))?;
    for organization in outcome.ownerless_organizations {
        output(&format!(
            "restore_owner_missing organization={organization}\n"
        ))?;
    }
    Ok(())
}

fn step_quarantine(started_at: DateTime<Utc>) -> Result<(), &'static str> {
    let done = failover::with_failover(|failover| async move {
        failover
            .quarantine(started_at)
            .await
            .map_err(|e| failover::failed(&e, "restore_step_failed"))
    })?;
    output(&format!(
        "restore step 6: letters_cancelled={} provider_calls_held={}\n",
        done.letters_cancelled, done.provider_calls_held
    ))
}

fn step_open_cabinet(mode: RestoreMode, started_at: DateTime<Utc>) -> Result<(), &'static str> {
    failover::with_failover(|failover| async move {
        failover
            .open_cabinet(mode, started_at)
            .await
            .map_err(|e| failover::failed(&e, e.0))
    })?;
    output("restore step 11a: cabinet open without reports\n")
}

/// Step 16, after a passed `restore verify`: the journal pause goes first,
/// recorded in the step's row; billing waits for a reconciled provider.
fn step_release(started_at: DateTime<Utc>) -> Result<(), &'static str> {
    let (journal, released) = failover::with_failover(|failover| async move {
        let guard = failover
            .prepare_release(started_at)
            .await
            .map_err(|e| failover::failed(&e, e.0))?;
        if guard.already_released() {
            confirm_journal_resume().await?;
            return Ok((
                false,
                guard
                    .commit(false)
                    .await
                    .map_err(|_| "restore_step_failed")?,
            ));
        }
        let journal = match change_journal_pause(None).await {
            Ok(changed) => changed,
            Err("journal_maint_resume_failed") => {
                change_journal_pause(Some("restore: step 16 resume unconfirmed"))
                    .await
                    .map_err(|_| "restore_journal_pause_unconfirmed")?;
                return Err("journal_maint_resume_failed");
            }
            Err(error) => return Err(error),
        };
        let released = match guard.commit(journal).await {
            Ok(released) => released,
            Err(error) => {
                if journal
                    && !failover
                        .release_committed(started_at)
                        .await
                        .unwrap_or(false)
                {
                    change_journal_pause(Some("restore: step 16 commit unconfirmed"))
                        .await
                        .map_err(|_| "restore_journal_pause_unconfirmed")?;
                }
                return Err(failover::failed(&error, "restore_step_failed"));
            }
        };
        Ok((journal, released))
    })?;
    output(&format!(
        "restore step 16: released={} kept={} journal_maint_resumed={journal}\n",
        released.released.join(","),
        released.kept.join(",")
    ))
}

/// Step 10 and its retry: `api billing-reconcile --since` (4-04, `cp_api`
/// from this environment), then its exit code decides the release.
fn billing_reconcile(since: DateTime<Utc>) -> Result<(), &'static str> {
    let exit_code = run_api_reconcile(since)?;
    let release = failover::with_failover(|failover| async move {
        failover
            .release_billing(exit_code)
            .await
            .map_err(|e| failover::failed(&e, "restore_step_failed"))
    })?;
    output(&format!(
        "restore step 10: exit_code={exit_code} reconciled={} pauses_released={} calls_released={} calls_dropped={}\n",
        release.reconciled, release.pauses_released, release.calls_released, release.calls_dropped
    ))?;
    if release.reconciled {
        Ok(())
    } else {
        Err("billing_not_reconciled")
    }
}

pub(crate) fn run_api_reconcile(since: DateTime<Utc>) -> Result<i32, &'static str> {
    let binary = std::env::current_exe()
        .map_err(|_| "api_binary_missing")?
        .with_file_name(API_BINARY);
    let status = Command::new(binary)
        .arg("billing-reconcile")
        .arg("--since")
        .arg(since.to_rfc3339())
        .stdin(Stdio::null())
        .status()
        .map_err(|_| "api_binary_missing")?;
    status.code().ok_or("billing_reconcile_killed")
}

/// The journal cleanup pause, under the journal's `failover` login:
/// `Some(reason)` sets it (step 1), `None` lifts it (step 16).
fn journal_pause(reason: Option<&str>) -> Result<bool, &'static str> {
    failover::block_on(change_journal_pause(reason))
}

async fn confirm_journal_resume() -> Result<(), &'static str> {
    let settings = settings::load_journal_failover()?;
    let journal = metrilark_storage::postgres::lazy_pool(&settings, "journal_failover_db")
        .map_err(|_| "journal_failover_credentials_invalid")?;
    let state = mirror::maintenance_resumed(&journal).await;
    journal.close().await;
    if matches!(state, Ok(true)) {
        Ok(())
    } else {
        Err("restore_journal_resume_unconfirmed")
    }
}

async fn change_journal_pause(reason: Option<&str>) -> Result<bool, &'static str> {
    let settings = settings::load_journal_failover()?;
    let journal = metrilark_storage::postgres::lazy_pool(&settings, "journal_failover_db")
        .map_err(|_| "journal_failover_credentials_invalid")?;
    let changed = match reason {
        Some(reason) => mirror::pause_maintenance(&journal, reason)
            .await
            .map_err(|_| "journal_maint_pause_failed"),
        None => mirror::resume_maintenance(&journal)
            .await
            .map_err(|_| "journal_maint_resume_failed"),
    };
    journal.close().await;
    changed
}

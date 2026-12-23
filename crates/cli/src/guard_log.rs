//! `metrilark journal-guard` events through `tracing` (4-08 S5, K-8): one
//! catalog message per closed `journal_guard_*` code, the code in `code`
//! and the static fields the guard has always reported. A fatal refusal is
//! `journal_guard_exit` with its own static code in `reason`.
use metrilark_ingestion::journal_guard::{GuardEvent, GuardTimings, format_lsn, is_sqlstate};
use std::time::Duration;

/// The binary's module path (`metrilark::…`) is not a `metrilark_*` crate,
/// and the log layer keeps fields only for those.
const TARGET: &str = "metrilark_cli::journal_guard";

pub fn log(event: &GuardEvent) {
    let code = event.code();
    match event {
        GuardEvent::Started { timings } => started(code, timings),
        GuardEvent::AllowDegraded { value } if event.level() == "error" => {
            tracing::error!(target: TARGET, code, guard_value = *value, "journal guard read journal.allow_degraded");
        }
        GuardEvent::AllowDegraded { value } => {
            tracing::info!(target: TARGET, code, guard_value = *value, "journal guard read journal.allow_degraded");
        }
        GuardEvent::Reconciled { decision } => {
            tracing::info!(target: TARGET, code, guard_decision = *decision, "journal guard reconciled the durability mode");
        }
        GuardEvent::StandbyNode => {
            tracing::info!(target: TARGET, code, "journal guard is on a standby; nothing is changed");
        }
        GuardEvent::PrimaryNode => {
            tracing::info!(target: TARGET, code, "journal guard node is now a primary");
        }
        GuardEvent::Degraded { cause, from_lsn } => {
            // An unknown position (unlogged at start) leaves the field out.
            let from_lsn = from_lsn.map(format_lsn);
            let from_lsn = from_lsn.as_deref();
            tracing::warn!(target: TARGET, code, guard_cause = *cause, guard_from_lsn = from_lsn, "journal durability degraded; synchronous standby cleared");
        }
        GuardEvent::DegradeForbidden { cause } => {
            tracing::error!(target: TARGET, code, guard_cause = *cause, "journal degradation forbidden by journal.allow_degraded");
        }
        GuardEvent::RestoredSynchronous => {
            tracing::error!(target: TARGET, code, "journal guard restored the synchronous standby setting");
        }
        GuardEvent::ReturnStarted => {
            tracing::info!(target: TARGET, code, "journal durability return started");
        }
        GuardEvent::ReturnLsn { to_lsn } => {
            let to_lsn = format_lsn(*to_lsn);
            let to_lsn = to_lsn.as_str();
            tracing::info!(target: TARGET, code, guard_to_lsn = to_lsn, "journal durability return position sampled");
        }
        GuardEvent::ReturnAborted { cause } => {
            tracing::warn!(target: TARGET, code, guard_cause = *cause, "journal durability return aborted");
        }
        GuardEvent::Synchronous {
            to_lsn,
            caught_up_lsn,
        } => {
            let (to_lsn, caught_up_lsn) = (format_lsn(*to_lsn), format_lsn(*caught_up_lsn));
            let (to_lsn, caught_up_lsn) = (to_lsn.as_str(), caught_up_lsn.as_str());
            tracing::info!(target: TARGET, code, guard_to_lsn = to_lsn, guard_caught_up_lsn = caught_up_lsn, "journal durability synchronous again");
        }
        GuardEvent::Terminated { pid, role } => {
            tracing::warn!(target: TARGET, code, guard_pid = *pid, guard_role = *role, "journal guard reaper terminated a backend");
        }
        GuardEvent::RetentionDeleted { rows } => {
            tracing::info!(target: TARGET, code, guard_rows = *rows, "journal guard deleted expired durability_log rows");
        }
        GuardEvent::StepFailed { step, sqlstate } => {
            let sqlstate = sqlstate.as_deref().filter(|state| is_sqlstate(state));
            tracing::error!(target: TARGET, code, guard_step = *step, sqlstate, "journal guard step failed; retrying next tick");
        }
        GuardEvent::Stopping { signal } => {
            tracing::info!(target: TARGET, code, guard_signal = *signal, "journal guard stopping");
        }
        GuardEvent::Exit { code: reason } => {
            tracing::error!(target: TARGET, code, reason = *reason, "journal guard refused to run");
        }
    }
}

fn started(code: &str, timings: &GuardTimings) {
    tracing::info!(
        target: TARGET,
        code,
        guard_tick_ms = millis(timings.tick),
        guard_entry_ms = millis(timings.entry),
        guard_syncrep_entry_ms = millis(timings.syncrep_entry),
        guard_return_streak_ms = millis(timings.return_streak),
        guard_return_spacing_ms = millis(timings.return_spacing),
        guard_reaper_xact_ms = millis(timings.reaper_xact),
        guard_sampler_xact_ms = millis(timings.sampler_xact),
        "journal guard started"
    );
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests;

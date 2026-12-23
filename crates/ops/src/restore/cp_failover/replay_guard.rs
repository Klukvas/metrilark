//! Step 12 `before-replay` refuses with `replay_already_done` once a replay
//! may have run: rolling the cursor back again would replay the journal
//! once more onto aggregates that already hold it.
//!
//! The typed `--started-at` alone does not identify the restore: a rerun
//! with another value would miss the complete row of the first run. The
//! audit trail of the base does. A restored or promoted base can keep the
//! step 1 row of an earlier restore, and the copy identity is per backup,
//! so the window opens at the later of the latest `restore.run` step 1 row
//! and the newest step 3a row of either route after it: 3a is the first
//! write on a recovered or promoted control plane. A complete
//! `before_replay` of this copy inside the window refuses whatever start
//! time it recorded.
use super::FailoverError;
use super::steps::{Evidence, before_replay_rows, matches_replay};
use chrono::{DateTime, Utc};
use serde_json::Value;

/// Step 12 `before-replay`: today's check on the typed start time, plus the
/// same audit rows read inside the window of this restore. Reads only.
pub(super) async fn before_replay_refused(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    backup_id: &str,
    started_at: DateTime<Utc>,
    copy: &Value,
) -> Result<bool, FailoverError> {
    let typed = before_replay_rows(&mut *tx, started_at).await?;
    let window = match super::transition::restore_paused_at(tx).await? {
        Some(paused) => {
            let salt = super::verify::salt_step(&mut *tx, paused).await?;
            window_start(Some(paused), salt.map(|step| step.at))
        }
        None => None,
    };
    let window = match window {
        Some(at) => Some((at, before_replay_rows(&mut *tx, at).await?)),
        None => None,
    };
    let window = window.as_ref().map(|(at, rows)| (*at, rows.as_slice()));
    Ok(replay_already_done(
        &typed, started_at, window, backup_id, copy,
    ))
}

/// Where this restore's window opens: the later of the latest operator
/// step 1 row and the newest step 3a row at or after it.
///
/// Without a step 1 row there is no window, even with a 3a row: nothing
/// then bounds how old that 3a row is, and a base that kept a 3a row of an
/// earlier restore would refuse a new restore of the same backup by its old
/// complete row. Only the typed start time is checked there, as before.
pub(super) fn window_start(
    step_1: Option<DateTime<Utc>>,
    salt_check: Option<DateTime<Utc>>,
) -> Option<DateTime<Utc>> {
    let step_1 = step_1?;
    Some(salt_check.filter(|at| *at > step_1).unwrap_or(step_1))
}

/// `typed`: the rows read since `started_at`; `window`: where this
/// restore's window opens ([`window_start`]) and the rows read since then.
pub(super) fn replay_already_done(
    typed: &[Evidence],
    started_at: DateTime<Utc>,
    window: Option<(DateTime<Utc>, &[Evidence])>,
    backup_id: &str,
    copy: &Value,
) -> bool {
    let same_start = confirmed_before_replay(typed, started_at, copy)
        .is_some_and(|details| matches_replay(details, backup_id, started_at));
    // No window leaves only the typed start time. Refusing there would block
    // a legitimate restore with no evidence, so the check stays as it was.
    let in_window = window.is_some_and(|(at, rows)| {
        confirmed_before_replay(rows, at, copy)
            .is_some_and(|details| complete_for(details, backup_id))
    });
    same_start || in_window
}

/// The latest `before_replay` attempt at or after `since`, newest first as
/// the audit query returns it, when its result confirms its own pending
/// row for this copy. Only the latest attempt counts: a pending attempt
/// supersedes older successes. Equal timestamps leave the order unknown.
pub(super) fn confirmed_before_replay<'a>(
    rows: &'a [Evidence],
    since: DateTime<Utc>,
    copy: &Value,
) -> Option<&'a Value> {
    let mut rows = rows
        .iter()
        .filter(|row| row.at >= since && before_replay(&row.details));
    let (last, pending) = (rows.next()?, rows.next()?);
    (pending.at < last.at
        && super::audit::confirmed("12", &pending.details["result"], &last.details["result"])
            .is_some()
        && super::replay::copy(&last.details["result"]) == copy)
        .then_some(&last.details)
}

/// The rows the audit query selects: step 12 (`->>` reads a string or an
/// integer alike) in phase `before_replay`, never `before_replay_preflight`.
fn before_replay(details: &Value) -> bool {
    (details["step"] == "12" || details["step"] == 12)
        && details["result"]["phase"] == "before_replay"
}

/// A complete `before_replay` of this copy, whatever start time it recorded.
fn complete_for(details: &Value, backup_id: &str) -> bool {
    let result = &details["result"];
    result["complete"].as_bool() == Some(true) && result["backup_id"].as_str() == Some(backup_id)
}

#[cfg(test)]
#[path = "replay_guard_tests.rs"]
mod tests;

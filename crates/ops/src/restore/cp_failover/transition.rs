//! Validate the audit trail before starting step 15 and on its return.
//! This is an ordering check. It cannot certify the worker or open reports.
use super::{FailoverError, audit, ledger_gap, steps};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use uuid::Uuid;

const INVALID: FailoverError = FailoverError("restore_transition_unconfirmed");

#[derive(Debug, PartialEq, Eq)]
pub(super) struct History {
    pub(super) digest: [u8; 32],
    pub hourly: bool,
    pub(super) replay_pending: bool,
    pub(super) retained: Option<Box<ledger_gap::Retained>>,
    pub anchor: Option<Box<ledger_gap::WorkerAnchor>>,
    pub window: Option<crate::restore::verify::ledger::replay_window::ReplayWindow>,
    pub replay: Option<crate::restore::verify::ReplayCopy>,
}

// Read one overlapping row per page. Never drop the first pause or
// silently discard a tail of later mutations. Leave room for both
// audit rows of verification before starting a new attempt.
const MAX_EVENTS: usize = 4096;
const PAGE: usize = 256;

#[derive(Serialize, PartialEq)]
struct Row {
    id: Uuid,
    at: DateTime<Utc>,
    action: String,
    details: Value,
    operator: bool,
}

impl Row {
    fn step(&self) -> Option<&str> {
        (self.action == "restore.run")
            .then(|| self.details["step"].as_str())
            .flatten()
    }
    fn result(&self) -> &Value {
        &self.details["result"]
    }
    fn event(&self) -> (Uuid, &Value) {
        (self.id, &self.details)
    }
}

// Hash the full JSON array in order, then release report data after
// checking the fields required by the transition. Keep every
// event, including its type, actor, time and operation metadata.
#[derive(Default)]
struct Pages {
    rows: Vec<Row>,
    hash: Sha256,
    invalid_report: bool,
    reservation_prefix: Option<[u8; 32]>,
}

impl Pages {
    fn append(&mut self, mut row: Row) -> Result<(), FailoverError> {
        let prefix = if row.step() == Some("15") && row.result()["pending"] == true {
            Some(self.hash.clone().chain_update(b"]").finalize().into())
        } else {
            None
        };
        self.hash
            .update(if self.rows.is_empty() { b"[" } else { b"," });
        serde_json::to_writer(&mut self.hash, &row).map_err(|_| INVALID)?;
        if matches!(row.step(), Some("2" | "3" | "3a" | "4" | "5" | "5a" | "6"))
            && let Some(details) = row.details.as_object_mut()
        {
            details.remove("result");
        }
        if row.step() == Some("15") {
            let report = row.result();
            // Track even a report that precedes the first hourly
            // marker. Ordinary restores have different release rules.
            self.invalid_report |= if report["pending"] == true {
                report.get("checks").is_some() || report.get("ledger_binding").is_some()
            } else if report["verified"] == true {
                !self
                    .reservation_prefix
                    .zip(self.rows.last())
                    .is_some_and(|(digest, previous)| {
                        row.operator
                            && previous.operator
                            && previous.at < row.at
                            && previous.id < row.id
                            && super::verify::matches_binding(&digest, previous.result(), report)
                    })
            } else {
                !super::verify::allowed_hourly_report(report)
            };
            if let Some(result) = row.details.get_mut("result").and_then(Value::as_object_mut) {
                result.remove("checks");
            }
        }
        self.reservation_prefix = prefix;
        self.rows.push(row);
        Ok(())
    }

    fn finish(self) -> Result<(Vec<Row>, History), FailoverError> {
        // Losing the whole selection and both receipts must not silently
        // downgrade a registered recovery to an ordinary verification.
        let hourly = self.rows.iter().any(|r| match r.step() {
            Some("9.archive" | "9.hours") => true,
            Some("7") => !r.result()["observation"]["registered_cut"].is_null(),
            Some("9") => !r.result()["stage"]["live"].is_null(),
            _ => false,
        });

        // A retained journal range only requests replay. Either marker
        // is sufficient to require evidence, even across a page boundary.
        let replay_pending = self.rows.iter().any(|r| match r.step() {
            Some("7") => !r.result()["observation"]["replay_through"].is_null(),
            Some("9") => r.result()["stage"]["kind"] == "replay_pending",
            Some("9.retained") => true,
            _ => false,
        });
        if hourly && (self.invalid_report || replay_pending) {
            return Err(INVALID);
        }
        let digest = self.hash.chain_update(b"]").finalize().into();
        Ok((
            self.rows,
            History {
                digest,
                hourly,
                replay_pending,
                retained: None,
                anchor: None,
                replay: None,
                window: None,
            },
        ))
    }
}

/// The latest step 1 row: where the current restore began.
async fn restore_start(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<Option<Row>, FailoverError> {
    let Some(start)=sqlx::query!("/*cp:restore_transition_start*/ SELECT id,at,action,actor_kind,actor_user_id,target_type,target_id,details FROM public.operator_event WHERE action='restore.run' AND details->>'step'='1' ORDER BY id DESC LIMIT 1").fetch_optional(&mut **tx).await? else {
        return Ok(None);
    };
    Ok(Some(Row {
        id: start.id,
        at: start.at,
        action: start.action,
        details: start.details,
        operator: start.actor_kind == "operator"
            && start.actor_user_id.is_none()
            && start.target_type == "system"
            && start.target_id.is_none(),
    }))
}

/// When step 1 of the current restore paused the jobs, if an operator row
/// of step 1 is on record.
pub(super) async fn restore_paused_at(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<Option<DateTime<Utc>>, FailoverError> {
    let start = restore_start(tx).await?;
    Ok(start.filter(|row| row.operator).map(|row| row.at))
}

async fn history_rows(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    current: Option<&Value>,
    release: Option<&Value>,
) -> Result<Option<(Vec<Row>, History)>, FailoverError> {
    let limit = if release.is_some() {
        MAX_EVENTS
    } else {
        MAX_EVENTS - 2 + usize::from(current.is_some())
    };
    let Some(mut boundary) = restore_start(tx).await? else {
        return Ok(None);
    };
    let mut pages = Pages::default();
    loop {
        // A report may itself be several MiB. Keep only the lookahead
        // intact, since it can be the current attempt or the overlap with
        // the next query. Hash and compact earlier reports as they arrive.
        let mut stream = sqlx::query!("/*cp:restore_transition_rows*/ SELECT id,at,action,actor_kind,actor_user_id,target_type,target_id,details FROM public.operator_event WHERE id>=$1 AND action IN ('restore.run','failover.run','maintenance.pause','maintenance.resume','ledger.set_epoch') ORDER BY id LIMIT 257",boundary.id).fetch(&mut **tx);
        let mut expected_first = Some(boundary);
        let mut tail = None;
        let mut count = 0;
        while let Some(record) = std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
            let r = record?;
            let row = Row {
                id: r.id,
                at: r.at,
                action: r.action,
                details: r.details,
                operator: r.actor_kind == "operator"
                    && r.actor_user_id.is_none()
                    && r.target_type == "system"
                    && r.target_id.is_none(),
            };
            if let Some(previous) = tail.replace(row) {
                pages.append(previous)?;
            } else if tail != expected_first.take() {
                return Err(INVALID);
            }
            count += 1;
            if pages.rows.len() >= limit || count > PAGE + 1 {
                return Err(INVALID);
            }
        }
        let last = tail.ok_or(INVALID)?;
        if count == PAGE + 1 {
            boundary = last;
            continue;
        }
        if let Some(expected) = current {
            if !last.operator || last.step() != Some("15") || last.result() != expected {
                return Err(INVALID);
            }
        } else {
            if release.is_some_and(|expected| !last.operator || &last.details != expected) {
                return Err(INVALID);
            }
            pages.append(last)?;
        }
        return pages.finish().map(Some);
    }
}

pub(super) async fn inspect(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    since: DateTime<Utc>,
    current: Option<&Value>,
) -> Result<Option<History>, FailoverError> {
    inspect_chain(tx, since, current, None).await
}

/// A syntactically complete report is insufficient after registered recovery.
/// Revisit the same audit stream under the release lock, including its tail.
pub(super) async fn confirm_release(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    since: DateTime<Utc>,
    last: &Value,
) -> Result<(), FailoverError> {
    let history = Box::pin(inspect_chain(tx, since, None, Some(last))).await?;
    if history.as_ref().is_some_and(|h| h.replay_pending) {
        return Err(INVALID);
    }
    if let Some(h) = history.as_ref().filter(|h| h.hourly) {
        if !h
            .replay
            .as_ref()
            .is_some_and(|r| r.supports(&last["result"]))
        {
            return Err(INVALID);
        }
        h.anchor.as_ref().ok_or(INVALID)?.check_members(tx).await?;
    }
    if last["result"].get("ledger_binding").is_some() != history.is_some_and(|h| h.hourly) {
        return Err(INVALID);
    }
    Ok(())
}

async fn inspect_chain(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    since: DateTime<Utc>,
    current: Option<&Value>,
    release: Option<&Value>,
) -> Result<Option<History>, FailoverError> {
    let Some((rows, mut history)) = history_rows(tx, current, release).await? else {
        return Ok(None);
    };
    // A final result cannot stand alone. Preflight refusals have a
    // different phase and cannot obscure a missing completion.
    let mut before = None;
    let mut both = false;
    for (step, phase) in [
        ("12", Some("before_replay")),
        ("12", Some("after_replay")),
        ("13", None),
        ("14", None),
    ] {
        let mut events = rows.iter().rev().filter(|row| {
            row.at >= since && row.step() == Some(step) && row.result()["phase"].as_str() == phase
        });
        if let Some(done) = events.next() {
            let pending = events.next().ok_or(INVALID)?;
            pair(step, pending, done)?;
            if step == "12" {
                if done.result()["started_at"] != json!(since) {
                    return Err(INVALID);
                }
                if phase == Some("before_replay") {
                    before = Some(done);
                } else {
                    let first = before.ok_or(INVALID)?;
                    if first.id >= pending.id
                        || first.at >= pending.at
                        || first.result()["backup_id"] != done.result()["backup_id"]
                        || super::replay::copy(first.result()) != super::replay::copy(done.result())
                    {
                        return Err(INVALID);
                    }
                    history.replay = Some(crate::restore::verify::ReplayCopy {
                        backup_id: done.result()["backup_id"]
                            .as_str()
                            .ok_or(INVALID)?
                            .to_owned(),
                        manifest_sha256: super::replay::copy(done.result())["manifest_sha256"]
                            .as_str()
                            .ok_or(INVALID)?
                            .to_owned(),
                        ledger: None,
                    });
                    both = true;
                }
            }
        }
    }
    if before.is_some() && !both {
        return Err(INVALID);
    }
    if history.replay_pending {
        history.retained = retained_range(&rows, since);
    }
    if !history.hourly {
        // A later gap cannot settle an earlier unresolved interval.
        let mut attempts = BTreeSet::new();
        let mut events = rows.iter();
        while let Some(row) = events.as_slice().first() {
            if row.step() == Some("14") {
                completed("14", &mut events, &mut attempts)?;
            } else {
                events.next();
            }
        }
    }
    if history.hourly {
        let (anchor, remaining) = Box::pin(through_billing(tx, &rows, since)).await?;
        subsequent(remaining, since)?;
        history.window = Some(anchor.replay_window());
        history.replay.as_mut().ok_or(INVALID)?.ledger = Some(anchor.ledger_pin().clone());
        history.anchor = Some(anchor);
    }
    Ok(Some(history))
}

// Keep incomplete attempts diagnosable. Only a single ordered replay
// can be checked against the worker, even if a later marker looks valid.
fn retained_range(rows: &[Row], since: DateTime<Utc>) -> Option<Box<ledger_gap::Retained>> {
    let start = rows.first()?;
    if start.step() != Some("1")
        || start.at < since
        || !start.operator
        || !start.result()["paused"].is_array()
        || rows.iter().any(|r| {
            r.action == "failover.run"
                || matches!(
                    r.details["helper"].as_str(),
                    Some("ledger_restore_gap" | "ledger_archive_load")
                )
        })
    {
        return None;
    }
    let mut steps = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| matches!(r.step(), Some("7" | "8" | "9" | "9.retained")));
    let mut prev = start;
    let mut opening = 0;
    for step in ["7", "8", "9"] {
        let (index, next) = steps.next()?;
        if !next.operator || next.step() != Some(step) || next.id <= prev.id || next.at <= prev.at {
            return None;
        }
        opening = index;
        prev = next;
    }
    let marker = match steps.next() {
        None => None,
        Some((index, row))
            if index == opening + 1
                && row.step() == Some("9.retained")
                && row.operator
                && row.id > prev.id
                && row.at > prev.at
                && steps.next().is_none() =>
        {
            Some(row.event())
        }
        _ => return None,
    };
    ledger_gap::Retained::parse(start.id, prev.event(), marker)
}

/// Only an uninterrupted step 9 may receive the original source receipt.
/// A later verification can read that receipt but cannot create one.
pub(super) async fn retained_tail(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<Box<ledger_gap::Retained>, FailoverError> {
    let (rows, history) = history_rows(tx, None, None).await?.ok_or(INVALID)?;
    if !history.replay_pending
        || !matches!(rows.last().and_then(Row::step), Some("9" | "9.retained"))
    {
        return Err(INVALID);
    }
    retained_range(&rows, rows.first().ok_or(INVALID)?.at).ok_or(INVALID)
}

fn pair(step: &str, pending: &Row, done: &Row) -> Result<Uuid, FailoverError> {
    if !pending.operator
        || !done.operator
        || pending.step() != Some(step)
        || done.step() != Some(step)
        || pending.id >= done.id
        || pending.at >= done.at
    {
        return Err(INVALID);
    }
    audit::confirmed(step, pending.result(), done.result()).ok_or(INVALID)
}

/// Step 11 is observable only immediately after step 10. A later
/// cabinet opening or ClickHouse result cannot stand in for it.
pub(super) async fn before_ingestion(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    since: DateTime<Utc>,
) -> Result<(Box<ledger_gap::WorkerAnchor>, [u8; 32]), FailoverError> {
    if !audit::serialize(tx).await? {
        return Err(INVALID);
    }
    let (rows, history) = history_rows(tx, None, None).await?.ok_or(INVALID)?;
    let (anchor, remaining) = Box::pin(through_billing(tx, &rows, since)).await?;
    if !remaining.is_empty() {
        return Err(INVALID);
    }
    Ok((anchor, history.digest))
}

async fn through_billing<'a>(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    rows: &'a [Row],
    since: DateTime<Utc>,
) -> Result<(Box<ledger_gap::WorkerAnchor>, &'a [Row]), FailoverError> {
    let start = rows.first().ok_or(INVALID)?;
    if start.step() != Some("1")
        || start.at < since
        || !start.operator
        || !start.result()["paused"].is_array()
        || rows.windows(2).any(|p| p[0].id >= p[1].id)
    {
        return Err(INVALID);
    }
    let index = rows
        .iter()
        .position(|r| matches!(r.step(), Some("9.archive" | "9.hours")))
        .ok_or(INVALID)?;
    let (early, tail) = rows.split_at(index);
    let [choice, reservation, completed, later @ ..] = tail else {
        return Err(INVALID);
    };
    let applied = early.last().ok_or(INVALID)?;
    if applied.step() != Some("9")
        || applied.result()["stage"]["kind"] != "applied"
        || !applied.operator
        || !choice.operator
        || !reservation.operator
        || !completed.operator
        || choice.step() != Some("9.archive")
        || reservation.step() != Some("9.hours")
        || completed.step() != Some("9.hours")
        || applied.result()["pause"] != json!(start.id)
        || early.iter().any(|row| {
            row.action == "failover.run"
                || (row.step() == Some("9") && !row.operator)
                || matches!(
                    row.step(),
                    Some("10" | "11" | "11a" | "12" | "13" | "14" | "15" | "16" | "done")
                )
        })
    {
        return Err(INVALID);
    }
    let op = serde_json::from_value::<Uuid>(applied.result()["operation_id"].clone())
        .map_err(|_| INVALID)?;
    if op.is_nil() {
        return Err(INVALID);
    }
    let anchor = Box::pin(ledger_gap::audit_pair(
        tx,
        start.id,
        early
            .iter()
            .filter(|row| row.step() == Some("9"))
            .map(Row::event),
        op,
        choice.event(),
        reservation.event(),
        completed.event(),
    ))
    .await?;
    if !audit::lock_pause(tx, "all").await? {
        return Err(INVALID);
    }
    for job in steps::BILLING_PAUSES {
        if audit::lock_pause(tx, job).await? {
            return Err(INVALID);
        }
    }
    Ok((anchor, after_billing(later)?))
}

/// A pending record can be superseded after a crash, or after a linked
/// failure. Neither one counts as success. The next operation must be
/// an immediate retry on exactly the same target with a fresh attempt.
fn completed<'a>(
    step: &str,
    events: &mut std::slice::Iter<'a, Row>,
    attempts: &mut BTreeSet<Uuid>,
) -> Result<&'a Row, FailoverError> {
    let mut pending = events.next().ok_or(INVALID)?;
    loop {
        let row = events.next().ok_or(INVALID)?;
        if pending.step() != Some(step)
            || row.step() != Some(step)
            || !pending.operator
            || !row.operator
            || pending.at >= row.at
            || pending.id >= row.id
        {
            return Err(INVALID);
        }
        let retry = if row.result()["pending"] == true {
            row
        } else if audit::failed(step, pending.result(), row.result()) {
            let next = events.next().ok_or(INVALID)?;
            if next.step() != Some(step) || next.at <= row.at || next.id <= row.id {
                return Err(INVALID);
            }
            next
        } else {
            if !attempts.insert(pair(step, pending, row)?) {
                return Err(INVALID);
            }
            return Ok(row);
        };
        if !attempts.insert(audit::retry(step, pending.result(), retry.result()).ok_or(INVALID)?) {
            return Err(INVALID);
        }
        pending = retry;
    }
}

/// A failed preflight has not reserved a mutation. It can only prefix
/// its matching phase, and cannot replace either half of the attempt.
fn preflights(
    events: &mut std::slice::Iter<'_, Row>,
    phase: &str,
    since: DateTime<Utc>,
) -> Result<(), FailoverError> {
    let diagnostic = if phase == "before_replay" {
        "before_replay_preflight"
    } else {
        "after_replay"
    };
    let mut copy = None;
    while let Some(row) = events.as_slice().first() {
        let r = row.result();
        if row.step() != Some("12") || r.get("attempt").is_some() || r["phase"] != diagnostic {
            break;
        }
        let code = r["code"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or(INVALID)?;
        let backup = r["backup_id"].as_str().ok_or(INVALID)?;
        if r["complete"] != false
            || r.get("pending").is_some()
            || r["started_at"] != json!(since)
            || copy.replace(backup).is_some_and(|id| id != backup)
            || !r["sub_steps"].as_array().is_some_and(|steps| {
                steps.iter().any(|entry| {
                    matches!(entry["status"].as_str(), Some("refused" | "failed"))
                        && entry["code"] == code
                })
            })
        {
            return Err(INVALID);
        }
        events.next();
    }
    if let Some(copy) = copy {
        let pending = events.as_slice().first().ok_or(INVALID)?.result();
        if pending["phase"] != phase || pending["backup_id"] != copy || pending["pending"] != true {
            return Err(INVALID);
        }
    }
    Ok(())
}

fn after_billing(rows: &[Row]) -> Result<&[Row], FailoverError> {
    if rows
        .iter()
        .any(|r| !r.operator || r.details.get("operation").is_some())
    {
        return Err(INVALID);
    }
    let mut events = rows.iter();
    let mut resumed = Vec::with_capacity(steps::BILLING_PAUSES.len() + 1);
    for job in steps::BILLING_PAUSES {
        let row = events.next().ok_or(INVALID)?;
        if row.action != "maintenance.resume" || row.details != json!({"job":job,"changed":true}) {
            return Err(INVALID);
        }
        resumed.push(row);
    }
    let billing = events.next().ok_or(INVALID)?;
    // `release_billing` commits each resume before it begins the step-10
    // row, so its `pauses_released` speaks only of resumes written before
    // it. A row begun alongside or ahead of them is not their result.
    resumed.push(billing);
    if resumed.windows(2).any(|pair| pair[0].at >= pair[1].at)
        || billing.step() != Some("10")
        || billing.result()["reconciled"] != true
        || billing.result()["exit_code"] != super::quarantine::RECONCILED
        || billing.result()["pauses_released"] != steps::BILLING_PAUSES.len()
    {
        return Err(INVALID);
    }
    Ok(events.as_slice())
}

fn subsequent(rows: &[Row], since: DateTime<Utc>) -> Result<(), FailoverError> {
    let mut events = rows.iter();
    // 11a confirms cabinet policy only. The operator's step 11 still
    // requires independent evidence before step 15 can pass.
    let cabinet = events.next().ok_or(INVALID)?;
    let reconciled = cabinet.result()["registry_reconciled"]
        .as_bool()
        .ok_or(INVALID)?;
    if cabinet.step() != Some("11a")
        || !matches!(
            (cabinet.result()["mode"].as_str(), reconciled),
            (Some("promote"), _) | (Some("pitr"), true)
        )
    {
        return Err(INVALID);
    }
    let mut attempts = BTreeSet::new();
    let mut copy = None;
    let mut take = |step: &str,
                    phase: Option<&str>,
                    events: &mut std::slice::Iter<'_, Row>|
     -> Result<(), FailoverError> {
        if let Some(phase) = phase {
            preflights(events, phase, since)?;
        }
        let done = completed(step, events, &mut attempts)?;
        if let Some(phase) = phase {
            let result = done.result();
            if result["phase"] != phase
                || result["started_at"] != json!(since)
                || copy
                    .replace(result["backup_id"].clone())
                    .is_some_and(|id| id != result["backup_id"])
            {
                return Err(INVALID);
            }
        }
        Ok(())
    };
    take("12", Some("before_replay"), &mut events)?;
    take("12", Some("after_replay"), &mut events)?;
    take("13", None, &mut events)?;
    // There may be multiple proven gaps, or none.
    while events
        .as_slice()
        .first()
        .is_some_and(|row| row.step() == Some("14"))
    {
        take("14", None, &mut events)?;
    }
    // A verification retry supersedes an interrupted check. Never
    // accept a release here. A completed check was validated before compaction.
    let mut previous = None;
    for row in events {
        let r = row.result();
        let id = serde_json::from_value::<Uuid>(r["attempt"].clone()).map_err(|_| INVALID)?;
        if id.is_nil()
            || row.step() != Some("15")
            || !row.operator
            || (r["verified"] != false
                && (r["verified"] != true || r.get("ledger_binding").is_none()))
            || r["started_at"] != json!(since)
        {
            return Err(INVALID);
        }
        if r["pending"] == true && attempts.insert(id) {
            previous = Some(id);
        } else if r.get("pending").is_some() || previous.take() != Some(id) {
            return Err(INVALID);
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "transition_binding_tests.rs"]
mod binding_tests;

#[cfg(test)]
#[path = "transition_tests.rs"]
mod tests;

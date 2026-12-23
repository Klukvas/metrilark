//! The pinned list is computed from checked archive objects at the original
//! frontier. After a partial load use the same list, never a shorter one.
use super::{ArchivePlan, FailoverError, REFUSED, ReceiptRef, Stage};
use crate::restore::cp_restore::ledger::archive_load::LoadedDay;
use chrono::{DateTime, Timelike, Utc};
use metrilark_ingestion::journal_readback::{derived_uuid, hex};
use metrilark_metering::archive::object_key;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use uuid::Uuid;

fn reference(hash: Sha256) -> ReceiptRef {
    let sha256: [u8; 32] = hash.finalize().into();
    ReceiptRef {
        id: derived_uuid("metrilark-restore-archive-receipt-v1", &[&hex(&sha256)]),
        sha256,
    }
}

pub(super) fn inventory(
    source: ReceiptRef,
    frontier: DateTime<Utc>,
    plan: Option<&ArchivePlan>,
) -> Result<Option<ReceiptRef>, FailoverError> {
    inventory_from(list_hash(source), Some(frontier), plan)
}

pub(super) fn replay_inventory(
    source: ReceiptRef,
    plan: Option<&ArchivePlan>,
) -> Result<Option<ReceiptRef>, FailoverError> {
    inventory_from(list_hash(source), None, plan)
}

fn list_hash(source: ReceiptRef) -> Sha256 {
    Sha256::new()
        .chain_update(b"metrilark-gap-archive-list-v1\0")
        .chain_update(source.id.as_bytes())
        .chain_update(source.sha256)
}

/// Commit to the decoded list before the original seal is available.
/// The actor's reply will supply the frontier for the second check.
pub(super) fn planned(plan: Option<&ArchivePlan>) -> Result<Option<ReceiptRef>, FailoverError> {
    let sha = Sha256::new().chain_update(b"metrilark-gap-archive-plan-v1\0");
    inventory_from(sha, None, plan)
}

pub(super) fn check_frontier(
    frontier: DateTime<Utc>,
    plan: Option<&ArchivePlan>,
) -> Result<(), FailoverError> {
    inventory_from(
        Sha256::new().chain_update(b"metrilark-gap-archive-plan-v1\0"),
        Some(frontier),
        plan,
    )
    .map(|_| ())
}

fn inventory_from(
    mut sha: Sha256,
    frontier: Option<DateTime<Utc>>,
    plan: Option<&ArchivePlan>,
) -> Result<Option<ReceiptRef>, FailoverError> {
    let Some(plan) = plan else { return Ok(None) };
    let mut totals = BTreeMap::<Uuid, i64>::new();
    let mut previous: Option<chrono::NaiveDate> = None;
    for day in &plan.days {
        if frontier.is_some_and(|at| {
            day.day < at.date_naive() || (day.day == at.date_naive() && at.hour() == 23)
        }) || previous.is_some_and(|p| p.succ_opt() != Some(day.day))
            || day.sha256 == [0; 32]
            || object_key(day.day) != day.object_key
        {
            return Err(REFUSED);
        }
        let rows = day.usage.as_array().ok_or(REFUSED)?;
        sha.update(projection(&day.usage)?.as_bytes());
        if rows.len() != day.usage_rows {
            return Err(REFUSED);
        }
        for row in rows {
            let at = row["hour_utc"]
                .as_str()
                .and_then(|v| v.parse::<DateTime<Utc>>().ok())
                .ok_or(REFUSED)?;
            if at.date_naive() != day.day
                || at.minute() != 0
                || at.second() != 0
                || at.nanosecond() != 0
            {
                return Err(REFUSED);
            }
            let org = row["organization_id"]
                .as_str()
                .and_then(|s| Uuid::parse_str(s).ok())
                .filter(|v| !v.is_nil())
                .ok_or(REFUSED)?;
            let units = row["units"].as_i64().filter(|n| *n >= 0).ok_or(REFUSED)?;
            let count = totals.entry(org).or_default();
            *count = count.checked_add(units).ok_or(REFUSED)?;
        }
        previous = Some(day.day);
        sha.update(day.day.to_string().as_bytes());
        sha.update(day.sha256);
        sha.update((day.usage_rows as u64).to_be_bytes());
        sha.update((day.adjustment_rows as u64).to_be_bytes());
        // Also bind the exact decoded projection passed to the SQL helper.
        let mut projection = Sha256::new();
        serde_json::to_writer(&mut projection, &day.usage).map_err(|_| REFUSED)?;
        sha.update(projection.finalize());
    }
    if totals != plan.totals {
        return Err(REFUSED);
    }
    Ok(previous.map(|_| reference(sha)))
}

pub(super) fn receipt(
    inventory: Option<ReceiptRef>,
    inserted: i64,
    skipped: i64,
) -> Result<Option<ReceiptRef>, FailoverError> {
    if inserted < 0
        || skipped < 0
        || inserted.checked_add(skipped).is_none()
        || (inventory.is_none() && (inserted != 0 || skipped != 0))
    {
        return Err(REFUSED);
    }
    Ok(inventory.map(|v| {
        reference(
            Sha256::new()
                .chain_update(b"metrilark-gap-archive-result-v1\0")
                .chain_update(v.id.as_bytes())
                .chain_update(v.sha256)
                .chain_update(inserted.to_be_bytes())
                .chain_update(skipped.to_be_bytes()),
        )
    }))
}

pub(super) fn loaded(
    inventory: Option<ReceiptRef>,
    plan: Option<&ArchivePlan>,
    loaded: &[LoadedDay],
) -> Result<Stage, FailoverError> {
    let days = plan.map_or(&[][..], |p| p.days.as_slice());
    if loaded.len() != days.len() || inventory.is_some() == days.is_empty() {
        return Err(REFUSED);
    }
    let (mut inserted, mut skipped) = (0i64, 0i64);
    for (day, outcome) in days.iter().zip(loaded) {
        if day.day != outcome.day
            || outcome.inserted < 0
            || outcome.skipped < 0
            || outcome.inserted.checked_add(outcome.skipped)
                != Some(i64::try_from(day.usage_rows).map_err(|_| REFUSED)?)
        {
            return Err(REFUSED);
        }
        inserted = inserted.checked_add(outcome.inserted).ok_or(REFUSED)?;
        skipped = skipped.checked_add(outcome.skipped).ok_or(REFUSED)?;
    }
    Ok(Stage::Loaded {
        archive: receipt(inventory, inserted, skipped)?,
        inserted,
        skipped,
    })
}

/// Mirror the helper's array_to_json(text[]) protocol over its eight
/// consumed columns. Hash every row in order, including skipped rows.
fn projection(usage: &serde_json::Value) -> Result<String, FailoverError> {
    let mut hash = Sha256::digest(b"metrilark-archive-usage-v1");
    for row in usage.as_array().ok_or(REFUSED)? {
        let text = |name: &str| row[name].as_str().ok_or(REFUSED);
        let number = |name: &str| row[name].as_i64().map(|n| n.to_string()).ok_or(REFUSED);
        let fields = [
            text("organization_id")?,
            text("environment_id")?,
            text("env_kind")?,
            text("source_class")?,
            text("bill_class")?,
            &number("tariff_rules_version")?,
            text("hour_utc")?,
            &number("units")?,
        ];
        let bytes = serde_json::to_vec(&fields).map_err(|_| REFUSED)?;
        hash = Sha256::new()
            .chain_update(hash)
            .chain_update(bytes)
            .finalize();
    }
    Ok(hex(&hash))
}

async fn load_events(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    opened: Uuid,
) -> Result<Vec<serde_json::Value>, FailoverError> {
    let events=sqlx::query!("/*cp:restore_gap_archive_days*/ SELECT details FROM public.operator_event WHERE action='restore.run' AND details->>'helper'='ledger_archive_load' AND id>$1 ORDER BY id LIMIT 10001",opened).fetch_all(&mut **tx).await?;
    if events.len() > 10_000 {
        return Err(REFUSED);
    }
    Ok(events.into_iter().map(|row| row.details).collect())
}

/// A read bound only. The original inventory, load receipts and each
/// projection still have to match before dispatching any comparison.
pub(super) async fn replay_length(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    opened: Uuid,
) -> Result<usize, FailoverError> {
    Ok(load_events(tx, opened).await?.len())
}

/// Only the exact ordered prefix of this plan may already have committed.
/// A helper audit row is atomic with both the insertion and its skips.
pub(super) async fn history(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    opened: Uuid,
    plan: Option<&ArchivePlan>,
) -> Result<Vec<LoadedDay>, FailoverError> {
    let days = plan.map_or(&[][..], |p| p.days.as_slice());
    if days.len() > 10_000 {
        return Err(REFUSED);
    }
    let events = load_events(tx, opened).await?;
    if events.len() > days.len() {
        return Err(REFUSED);
    }
    events
        .into_iter()
        .zip(days)
        .map(|(d, day)| {
            if d["object_key"] != day.object_key
                || d["sha256"] != hex(&day.sha256)
                || d["usage_projection"] != projection(&day.usage)?
            {
                return Err(REFUSED);
            }
            let inserted = d["inserted"].as_i64().filter(|n| *n >= 0).ok_or(REFUSED)?;
            let skipped = d["skipped"].as_i64().filter(|n| *n >= 0).ok_or(REFUSED)?;
            if inserted.checked_add(skipped)
                != Some(i64::try_from(day.usage_rows).map_err(|_| REFUSED)?)
            {
                return Err(REFUSED);
            }
            Ok(LoadedDay {
                day: day.day,
                inserted,
                skipped,
            })
        })
        .collect()
}

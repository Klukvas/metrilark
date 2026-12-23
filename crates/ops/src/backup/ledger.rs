//! The selected backup sets the interval before the first daily GET.
//! The operator's preview dates and a listing of surviving days cannot
//! establish either edge of a recovery range.
use super::{
    manifest::{DoneManifest, ObjectEntry, Store, done_key, start_key, valid_backup_id},
    plan::{Plan, PlanPoint},
};
use crate::restore::cp_restore::ledger::{parse_sha256, sha256};
use chrono::{DateTime, NaiveDate, Utc};
use metrilark_metering::archive::{done_key as day_key, object_key};
use metrilark_storage::backup_store::{ManifestHistory, ManifestSink};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use uuid::Uuid;

#[path = "ledger_catalog.rs"]
pub(super) mod catalog;
#[path = "ledger_selection.rs"]
mod selection;
pub use selection::PlannedLedger;

const INVALID: &str = "ledger_backup_range_invalid";
const UNAVAILABLE: &str = "ledger_backup_range_unavailable";

/// May be persisted in an operation. It is not a substitute for re-reading
/// the first version of the chosen manifest on resume.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LedgerPin {
    pub at: DateTime<Utc>,
    pub point: PlanPoint,
    pub manifest_sha256: [u8; 32],
    pub from: NaiveDate,
    pub through: NaiveDate,
}

#[derive(Debug)]
pub struct LedgerCopy {
    pin: LedgerPin,
    objects: Vec<ObjectEntry>,
    origin: (Uuid, Uuid, i32),
    days: BTreeMap<NaiveDate, Day>,
}

#[derive(Debug)]
pub(crate) struct Day {
    pub object: (u64, [u8; 32]),
    pub done: (u64, [u8; 32]),
    pub object_version: String,
    pub done_version: String,
}

pub(super) fn claims_range(value: &Value) -> bool {
    value.get("archive_from").is_some() || value.get("archive_through").is_some()
}

fn date(field: &Value) -> Result<NaiveDate, &'static str> {
    let s = field.as_str().ok_or(INVALID)?;
    let day = s.parse::<NaiveDate>().map_err(|_| INVALID)?;
    if s.len() != 10 || day.to_string() != s {
        return Err(INVALID);
    }
    Ok(day)
}

fn entry(item: &ObjectEntry) -> Result<(u64, [u8; 32]), &'static str> {
    if item.size == 0
        || item
            .version_id
            .as_deref()
            .is_none_or(|v| v.is_empty() || v != v.trim() || v.eq_ignore_ascii_case("null"))
    {
        return Err(INVALID);
    }
    Ok((item.size, parse_sha256(&item.sha256).ok_or(INVALID)?))
}

pub(super) fn validate(done: &DoneManifest) -> Result<BTreeMap<NaiveDate, Day>, &'static str> {
    let from = date(&done.details["archive_from"])?;
    let through = date(&done.details["archive_through"])?;
    let count = (through - from).num_days() + 1;
    let last = through.and_hms_opt(23, 0, 0).ok_or(INVALID)?.and_utc();
    let ledger = done.cursors.ledger_cursor.as_ref().ok_or(INVALID)?;
    let journal = &done.cursors.journal;
    let meta = &journal.meta;
    let cursor = &journal.cursor;
    let origin = (meta.dataset_id, meta.activation_id, meta.epoch);
    if done.start.store != Store::Ledger
        || !done.salt_excluded
        || done.details.as_object().map(|m| m.len()) != Some(2)
        || count < 1
        || i64::try_from(done.objects.len()) != Ok(2 * count)
        || through >= done.finished_at.date_naive()
        || done.start.started_at > done.finished_at
        || done
            .finished_at
            .checked_add_signed(Store::Ledger.lifetime())
            != Some(done.expires_at)
        || meta.dataset_id.is_nil()
        || meta.activation_id.is_nil()
        || meta.epoch < 1
        || meta.generation < 1
        || origin != (ledger.dataset_id, ledger.activation_id, ledger.epoch)
        || origin != (cursor.dataset_id, cursor.activation_id, cursor.epoch)
        || ledger
            .sealed_until
            .is_none_or(|seal| seal < last || seal > done.finished_at)
    {
        return Err(INVALID);
    }
    let entries: BTreeMap<_, _> = done.objects.iter().map(|o| (o.key.as_str(), o)).collect();
    if entries.len() != done.objects.len() {
        return Err(INVALID);
    }
    let get = |key: String| entries.get(key.as_str()).copied().ok_or(INVALID);
    let mut days = BTreeMap::new();
    for day in from.iter_days().take_while(|d| *d <= through) {
        let object = get(object_key(day))?;
        let marker = get(day_key(day))?;
        days.insert(
            day,
            Day {
                object: entry(object)?,
                done: entry(marker)?,
                object_version: object.version_id.clone().ok_or(INVALID)?,
                done_version: marker.version_id.clone().ok_or(INVALID)?,
            },
        );
    }
    Ok(days)
}

pub(super) async fn original(
    evidence: &(impl ManifestHistory + ManifestSink),
    key: String,
) -> Result<Vec<u8>, &'static str> {
    let first = evidence
        .first_version(&key)
        .await
        .map_err(|e| e.code())?
        .ok_or(UNAVAILABLE)?;
    let current = evidence
        .current(&key)
        .await
        .map_err(|e| e.code())?
        .ok_or(UNAVAILABLE)?;
    if current != first {
        return Err("manifest_changed");
    }
    Ok(first)
}

impl LedgerCopy {
    /// Check the exact archived versions in addition to the live view.
    /// A later version with identical bytes cannot replace a lost original.
    pub async fn verify_versions(
        &self,
        source: &dyn metrilark_storage::backup_store::VersionedSource,
    ) -> Result<(), &'static str> {
        for entry in &self.objects {
            let version = entry.version_id.as_deref().ok_or(INVALID)?;
            let digest = source
                .digest_version(&entry.key, Some(version))
                .await
                .map_err(|error| error.code())?
                .ok_or(UNAVAILABLE)?;
            if digest.key != entry.key
                || digest.version_id.as_deref() != Some(version)
                || digest.size != entry.size
                || Some(digest.sha256) != parse_sha256(&entry.sha256)
            {
                return Err(INVALID);
            }
        }
        Ok(())
    }

    pub fn pin(&self) -> &LedgerPin {
        &self.pin
    }

    pub fn matches_origin(&self, dataset: Uuid, activation: Uuid, epoch: i32) -> bool {
        self.origin == (dataset, activation, epoch)
    }

    pub(crate) fn days(&self) -> &BTreeMap<NaiveDate, Day> {
        &self.days
    }

    /// Only read the two fixed keys. No history fallback or new selection
    /// if the selected copy disappears.
    pub async fn read(
        evidence: &(impl ManifestHistory + ManifestSink),
        plan: &Plan,
        now: DateTime<Utc>,
    ) -> Result<Self, &'static str> {
        let point = plan.ledger.as_ref().ok_or(UNAVAILABLE)?;
        if point.store != Store::Ledger
            || !valid_backup_id(&point.backup_id)
            || point.finished_at > plan.at
            || point.finished_at > now
            || point.expires_at <= now
        {
            return Err(INVALID);
        }
        let bytes = original(evidence, done_key(Store::Ledger, &point.backup_id)).await?;
        let done: DoneManifest = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
        if serde_json::from_slice::<PlanPoint>(&bytes).as_ref().ok() != Some(point)
            || serde_json::to_vec(&done).map_err(|_| INVALID)? != bytes
        {
            return Err(INVALID);
        }
        let days = validate(&done)?;
        let start = original(evidence, start_key(Store::Ledger, &point.backup_id)).await?;
        if serde_json::to_vec(&done.start).map_err(|_| INVALID)? != start {
            return Err(INVALID);
        }
        let meta = done.cursors.journal.meta;
        Ok(Self {
            objects: done.objects,
            pin: LedgerPin {
                at: plan.at,
                point: point.clone(),
                manifest_sha256: sha256(&bytes),
                from: *days.keys().next().ok_or(INVALID)?,
                through: *days.keys().next_back().ok_or(INVALID)?,
            },
            origin: (meta.dataset_id, meta.activation_id, meta.epoch),
            days,
        })
    }
}

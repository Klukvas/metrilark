//! Request preparation and plan binding: every inserted key lies inside the
//! locked lookup domain and is absent from the fresh lookup (insert-if-absent).
use super::error::EngineError;
use super::keys::{MAX_LOCK_KEYS, business_lock_hash, event_lock_hash, sorted_unique};
use super::types::{InsertPlan, KeyMatchRows, KeyRequest};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// ADR-0001 §10: at most 100 events per request.
const MAX_EVENTS: usize = 100;

type EventDomain = (Uuid, i16, String);
type BusinessDomain = (Uuid, String, [u8; 16]);
/// (environment_id, event_id) → (has_business_key, organization_id) of a planned record.
type PlannedRecords = BTreeMap<(Uuid, String), (bool, Uuid)>;

/// Validated, deduplicated request with its sorted lock hashes.
pub(crate) struct PreparedRequest {
    pub keys: KeyRequest,
    pub lock_hashes: Vec<i64>,
    pub has_business_keys: bool,
    events: BTreeSet<EventDomain>,
    businesses: BTreeSet<BusinessDomain>,
}

impl PreparedRequest {
    pub(crate) fn new(keys: KeyRequest) -> Result<Self, EngineError> {
        let keys = dedup(keys)?;
        let events: BTreeSet<EventDomain> = keys
            .events
            .iter()
            .flat_map(|group| {
                group
                    .event_ids
                    .iter()
                    .map(|id| (group.environment_id, group.source_class, id.clone()))
            })
            .collect();
        let businesses: BTreeSet<BusinessDomain> = keys
            .businesses
            .iter()
            .flat_map(|group| {
                group
                    .tags
                    .iter()
                    .map(|tag| (group.environment_id, group.name.clone(), *tag))
            })
            .collect();
        if events.is_empty() || events.len() > MAX_EVENTS {
            return Err(EngineError::InvalidRequest(
                "1..100 event keys are required",
            ));
        }
        let hashes: Vec<i64> = events
            .iter()
            .map(|(environment, source, id)| event_lock_hash(*environment, *source, id))
            .chain(
                businesses
                    .iter()
                    .map(|(environment, name, tag)| business_lock_hash(*environment, name, tag)),
            )
            .collect();
        let lock_hashes = sorted_unique(hashes);
        if lock_hashes.len() > MAX_LOCK_KEYS {
            return Err(EngineError::InvalidRequest("more than 300 lock keys"));
        }
        Ok(Self {
            has_business_keys: !businesses.is_empty(),
            keys,
            lock_hashes,
            events,
            businesses,
        })
    }

    /// Refuses plans outside the locked domain, duplicates, present keys and
    /// key/record mismatches (organization, business key coverage).
    pub(crate) fn check_plan<O>(
        &self,
        plan: &InsertPlan<O>,
        matches: &KeyMatchRows,
    ) -> Result<(), EngineError> {
        let stored: BTreeSet<EventDomain> = matches
            .events
            .iter()
            .map(|key| (key.environment_id, key.source_class, key.event_id.clone()))
            .collect();
        let mut planned = BTreeMap::new();
        for key in &plan.event_keys {
            let domain = (key.environment_id, key.source_class, key.event_id.clone());
            refuse(
                !self.events.contains(&domain),
                "event key outside the locked domain",
            )?;
            refuse(stored.contains(&domain), "event key already present")?;
            refuse(
                planned.insert(domain, key.organization_id).is_some(),
                "duplicate event key in plan",
            )?;
        }
        let records = check_records(plan, &planned)?;
        self.check_business_keys(plan, matches, &records)
    }

    /// Each business key belongs to a planned record with `has_business_key`
    /// and the same organization; each such record has at least one key.
    fn check_business_keys<O>(
        &self,
        plan: &InsertPlan<O>,
        matches: &KeyMatchRows,
        records: &PlannedRecords,
    ) -> Result<(), EngineError> {
        let stored: BTreeSet<(Uuid, String, Vec<u8>)> = matches
            .businesses
            .iter()
            .map(|key| (key.environment_id, key.name.clone(), key.bk_tag.clone()))
            .collect();
        let mut planned = BTreeSet::new();
        let mut covered = BTreeSet::new();
        for key in &plan.business_keys {
            let domain = (key.environment_id, key.name.clone(), key.bk_tag);
            refuse(
                !self.businesses.contains(&domain),
                "business key outside the locked domain",
            )?;
            let present = (key.environment_id, key.name.clone(), key.bk_tag.to_vec());
            refuse(stored.contains(&present), "business key already present")?;
            refuse(!planned.insert(domain), "duplicate business key in plan")?;
            let record = (key.environment_id, key.original_event_id.clone());
            let original = records.get(&record);
            refuse(
                !matches!(original, Some((true, _))),
                "business key without its business record",
            )?;
            refuse(
                original.map(|(_, org)| *org) != Some(key.organization_id),
                "business key organization differs from its record",
            )?;
            covered.insert(record);
        }
        let uncovered = records
            .iter()
            .any(|(record, (business, _))| *business && !covered.contains(record));
        refuse(uncovered, "business record without a planned business key")
    }
}

/// Records and event keys correspond one to one with the same organization;
/// returns (has_business_key, organization_id) per record.
fn check_records<O>(
    plan: &InsertPlan<O>,
    planned: &BTreeMap<EventDomain, Uuid>,
) -> Result<PlannedRecords, EngineError> {
    refuse(
        plan.records.len() != planned.len(),
        "records and event keys differ",
    )?;
    let mut records = BTreeMap::new();
    for record in &plan.records {
        let domain = (
            record.environment_id,
            record.source_class,
            record.event_id.clone(),
        );
        let organization = planned.get(&domain);
        refuse(organization.is_none(), "record without its event key")?;
        refuse(
            organization != Some(&record.organization_id),
            "event key organization differs from its record",
        )?;
        let value = (record.has_business_key, record.organization_id);
        refuse(
            records
                .insert((record.environment_id, record.event_id.clone()), value)
                .is_some(),
            "duplicate record",
        )?;
        refuse(
            i32::try_from(record.payload.len().saturating_add(120)).is_err(),
            "payload too large",
        )?;
    }
    Ok(records)
}

/// INSERT … SELECT unnest(...) must affect exactly one row per planned row.
pub(crate) fn expect_rows(planned: usize, inserted: u64) -> Result<(), EngineError> {
    refuse(
        u64::try_from(planned).ok() != Some(inserted),
        "inserted rows differ from the plan",
    )
}

fn refuse(condition: bool, reason: &'static str) -> Result<(), EngineError> {
    if condition {
        Err(EngineError::InvalidPlan(reason))
    } else {
        Ok(())
    }
}

/// Input tuples are deduplicated before the lookup (ADR-0002 §7); groups are unique.
fn dedup(keys: KeyRequest) -> Result<KeyRequest, EngineError> {
    let mut events = BTreeMap::new();
    for group in keys.events {
        let ids: &mut BTreeSet<String> = events
            .entry((group.environment_id, group.source_class))
            .or_default();
        ids.extend(group.event_ids);
    }
    let mut businesses = BTreeMap::new();
    for group in keys.businesses {
        let tags: &mut BTreeSet<[u8; 16]> = businesses
            .entry((group.environment_id, group.name))
            .or_default();
        tags.extend(group.tags);
    }
    if events.values().any(BTreeSet::is_empty) || businesses.values().any(BTreeSet::is_empty) {
        return Err(EngineError::InvalidRequest("empty lookup group"));
    }
    Ok(KeyRequest {
        events: events
            .into_iter()
            .map(
                |((environment_id, source_class), ids)| super::types::EventGroup {
                    environment_id,
                    source_class,
                    event_ids: ids.into_iter().collect(),
                },
            )
            .collect(),
        businesses: businesses
            .into_iter()
            .map(
                |((environment_id, name), tags)| super::types::BusinessGroup {
                    environment_id,
                    name,
                    tags: tags.into_iter().collect(),
                },
            )
            .collect(),
    })
}

#[cfg(test)]
mod tests;

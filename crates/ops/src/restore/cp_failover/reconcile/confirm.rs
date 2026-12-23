//! What reconcile does with each copy entry (ADR-0008 п. 7) and which copy
//! events it replays (ADR-0007 п. 11 step 2). Pure: the database and the
//! store are the caller's.
use super::read::{CopyEntry, CopyEvent, CopyState};
use super::void::VoidRecord;
use chrono::Duration;
use std::collections::{BTreeMap, BTreeSet};

/// The automatic rule's minimum age of the `scheduled` object before the
/// registry object (the cancel window, ADR-0008 п. 7).
pub const PROMOTE_MIN_AGE: Duration = Duration::days(7);

/// Which restore runs the reconcile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// `metrilark failover`: project and organization entries with an old
    /// enough `scheduled` apply without `--confirm`.
    Promote,
    /// PITR or a base copy: nothing applies without `--confirm`.
    Pitr,
}

impl Mode {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "promote" => Some(Mode::Promote),
            "pitr" => Some(Mode::Pitr),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Promote => "promote",
            Mode::Pitr => "pitr",
        }
    }
}

/// The fate of one copy entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// The control plane already holds it under the same number and id.
    Present,
    /// `deletion_registry_restore` with its own `registry_seq`.
    Apply,
    /// A reversible hold until `--confirm` or a void.
    Hold,
    /// A verified `registry_void/` record: neither applied nor held.
    Void,
}

/// Decides one entry. A present entry stays as it is; a void beats any
/// confirmation; `--confirm` confirms the whole list.
pub fn decide(
    copy: &CopyEntry,
    lifecycle: &[CopyEvent],
    voids: &[VoidRecord],
    mode: Mode,
    confirm: bool,
    present: bool,
) -> Decision {
    let entry = &copy.entry;
    if present {
        Decision::Present
    } else if voids
        .iter()
        .any(|void| void.registry_seq == entry.registry_seq && void.id == entry.id)
    {
        Decision::Void
    } else if confirm || (mode == Mode::Promote && scheduled_long_before(copy, lifecycle)) {
        Decision::Apply
    } else {
        Decision::Hold
    }
}

/// The highest number reconcile has written to `deletion_registry` for this
/// copy, by [`decide`] itself: an entry still held (`held`, the open holds)
/// or voided is never written; every other one was applied or present.
pub fn applied_max(copy: &CopyState, held: &BTreeSet<i64>) -> Option<i64> {
    copy.registry
        .iter()
        .filter(|entry| {
            let seq = entry.entry.registry_seq;
            let confirmed = !held.contains(&seq);
            decide(
                entry,
                &copy.lifecycle,
                &copy.voids,
                Mode::Pitr,
                confirmed,
                false,
            ) == Decision::Apply
        })
        .map(|entry| entry.entry.registry_seq)
        .max()
}

/// The highest number `deletion_registry_seq` must cover before reconcile
/// applies anything (R-16). `lower_bound - 1` already covers every copy
/// entry and the journal cursor, as `deletion_registry_restore` sets it; a
/// verified void may name a number whose entry the copy lacks.
pub fn registry_floor(copy: &CopyState, lower_bound: i64) -> i64 {
    copy.voids
        .iter()
        .map(|void| void.registry_seq)
        .fold(lower_bound - 1, i64::max)
}

/// A project or organization entry whose job has a `scheduled` object stored
/// at least seven days before the entry's object. Server times only: the
/// node key can forge the JSON, not `LastModified`. `property_key`, `user`
/// and break-glass fences (no window) never qualify.
fn scheduled_long_before(copy: &CopyEntry, lifecycle: &[CopyEvent]) -> bool {
    let entry = &copy.entry;
    let target = match entry.kind.as_str() {
        "project" => entry.project_id,
        "organization" => entry.organization_id,
        _ => None,
    };
    let Some(target) = target else {
        return false;
    };
    lifecycle.iter().any(|event| {
        event.event == "scheduled"
            && event.target_kind == entry.kind
            && event.target_id == target
            && event.deletion_job_id == Some(entry.id)
            && event.stored_at + PROMOTE_MIN_AGE <= copy.stored_at
    })
}

/// The copy events to replay, by number: every event the control plane
/// lacks, and the newest event of every job, so a job still in
/// `deleting.scheduled` gets its 72 hours and letter (step 4).
pub fn events_to_apply<'a>(
    lifecycle: &'a [CopyEvent],
    present: &BTreeSet<i64>,
) -> Vec<&'a CopyEvent> {
    let mut newest: BTreeMap<_, &CopyEvent> = BTreeMap::new();
    for event in lifecycle
        .iter()
        .filter(|event| event.deletion_job_id.is_some())
    {
        let kept = newest.entry(event.deletion_job_id).or_insert(event);
        if event.lifecycle_seq > kept.lifecycle_seq {
            *kept = event;
        }
    }
    let newest: BTreeSet<i64> = newest.values().map(|event| event.lifecycle_seq).collect();
    let mut chosen: Vec<&CopyEvent> = lifecycle
        .iter()
        .filter(|event| {
            !present.contains(&event.lifecycle_seq) || newest.contains(&event.lifecycle_seq)
        })
        .collect();
    chosen.sort_by_key(|event| event.lifecycle_seq);
    chosen
}

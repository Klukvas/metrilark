//! The copy read back for reconcile (ADR-0007 п. 11, ADR-0008 п. 7): the first
//! version of every `registry/`, `lifecycle/` and `registry_void/` object
//! through [`CopyHistory`], each checked against its own key. An object that
//! does not parse is counted and skipped: a mistake may only keep data.
use super::ReconcileError;
use super::void::{VoidKey, VoidRecord, verified_void};
use chrono::{DateTime, Utc};
use metrilark_storage::lifecycle_copy::{
    CopyHistory, FirstObject, HistoryPrefix, LifecycleKey, RegistryEntry,
};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

/// The highest registry, lifecycle or void number a copy object may carry:
/// 2^53. A real registry spends a few numbers a day, so no honest copy gets
/// near it, and it is the largest integer every JSON reader keeps exactly.
/// A forged object above it is skipped: it can neither overflow the lower
/// bound nor pin the sequences at their maximum. `deletion_registry_seq_floor`
/// refuses the same bound.
pub const MAX_COPY_SEQ: i64 = 1 << 53;

fn in_range(seq: i64) -> bool {
    (1..=MAX_COPY_SEQ).contains(&seq)
}

/// A `registry/` entry with the server time of its first version.
#[derive(Debug, Clone, PartialEq)]
pub struct CopyEntry {
    pub entry: RegistryEntry,
    /// The stored JSON, passed to `deletion_registry_restore` as it is.
    pub body: Value,
    pub stored_at: DateTime<Utc>,
}

/// A `lifecycle/` event with the server time of its first version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyEvent {
    pub lifecycle_seq: i64,
    /// `None` for an account deletion, which has no job.
    pub deletion_job_id: Option<Uuid>,
    pub target_kind: String,
    pub target_id: Uuid,
    pub event: String,
    pub at: DateTime<Utc>,
    pub stored_at: DateTime<Utc>,
}

/// Everything reconcile needs from the copy.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CopyState {
    pub registry: Vec<CopyEntry>,
    pub lifecycle: Vec<CopyEvent>,
    pub voids: Vec<VoidRecord>,
    /// Objects whose body did not match their key, or a void whose
    /// signature failed: never applied.
    pub skipped: usize,
}

impl CopyState {
    /// The highest number the copy has spent, registry or lifecycle.
    pub fn max_seq(&self) -> i64 {
        let registry = self.registry.iter().map(|copy| copy.entry.registry_seq);
        let lifecycle = self.lifecycle.iter().map(|event| event.lifecycle_seq);
        registry.chain(lifecycle).max().unwrap_or(0)
    }
}

/// Reads the three prefixes. A store failure stops the reconcile: restore
/// waits for the copy (ADR-0007 п. 11).
pub async fn read_copy(
    history: &dyn CopyHistory,
    void_key: &VoidKey,
) -> Result<CopyState, ReconcileError> {
    let mut state = CopyState::default();
    for object in fetch(history, HistoryPrefix::Registry).await? {
        match registry_entry(&object) {
            Some(entry) => state.registry.push(entry),
            None => state.skipped += 1,
        }
    }
    for object in fetch(history, HistoryPrefix::Lifecycle).await? {
        match lifecycle_event(&object) {
            Some(event) => state.lifecycle.push(event),
            None => state.skipped += 1,
        }
    }
    for object in fetch(history, HistoryPrefix::RegistryVoid).await? {
        match verified_void(&object, void_key).filter(|void| in_range(void.registry_seq)) {
            Some(void) => state.voids.push(void),
            None => state.skipped += 1,
        }
    }
    state.registry.sort_by_key(|copy| copy.entry.registry_seq);
    state.lifecycle.sort_by_key(|event| event.lifecycle_seq);
    Ok(state)
}

async fn fetch(
    history: &dyn CopyHistory,
    prefix: HistoryPrefix,
) -> Result<Vec<FirstObject>, ReconcileError> {
    history
        .read_first(prefix)
        .await
        .map_err(|error| ReconcileError(error.code()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistryBody {
    registry_seq: i64,
    id: Uuid,
    kind: String,
    organization_id: Option<Uuid>,
    project_id: Option<Uuid>,
    user_id: Option<Uuid>,
    up_to_generation: Option<i64>,
    key_name: Option<String>,
    fenced_at: DateTime<Utc>,
}

/// A `registry/` object whose body names the same entry as its key.
pub fn registry_entry(object: &FirstObject) -> Option<CopyEntry> {
    let body: Value = serde_json::from_slice(&object.body).ok()?;
    let parsed = RegistryBody::deserialize(&body).ok()?;
    let entry = RegistryEntry {
        registry_seq: parsed.registry_seq,
        id: parsed.id,
        kind: parsed.kind,
        organization_id: parsed.organization_id,
        project_id: parsed.project_id,
        user_id: parsed.user_id,
        up_to_generation: parsed.up_to_generation,
        key_name: parsed.key_name,
        fenced_at: parsed.fenced_at,
    };
    let known = matches!(
        entry.kind.as_str(),
        "project" | "organization" | "property_key" | "user"
    );
    (known && in_range(entry.registry_seq) && entry.key() == object.key).then_some(CopyEntry {
        entry,
        body,
        stored_at: object.last_modified,
    })
}

#[derive(Deserialize)]
struct Target {
    kind: String,
    id: Uuid,
}

#[derive(Deserialize)]
struct EventBody {
    lifecycle_seq: i64,
    deletion_job_id: Option<Uuid>,
    target: Target,
    event: String,
    at: DateTime<Utc>,
}

/// A `lifecycle/` object whose body repeats its key's number, job and event;
/// the nil job of the key is an account deletion's missing job.
pub fn lifecycle_event(object: &FirstObject) -> Option<CopyEvent> {
    let key = LifecycleKey::parse(&object.key)?;
    let body: EventBody = serde_json::from_slice(&object.body).ok()?;
    let job = (!key.deletion_job_id.is_nil()).then_some(key.deletion_job_id);
    let same = body.lifecycle_seq == key.lifecycle_seq
        && body.deletion_job_id == job
        && body.event == key.event;
    let known = matches!(
        body.target.kind.as_str(),
        "project" | "organization" | "property_keys" | "user"
    );
    (same && known && in_range(key.lifecycle_seq)).then_some(CopyEvent {
        lifecycle_seq: key.lifecycle_seq,
        deletion_job_id: job,
        target_kind: body.target.kind,
        target_id: body.target.id,
        event: key.event,
        at: body.at,
        stored_at: object.last_modified,
    })
}

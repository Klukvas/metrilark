//! Engine-owned input/output types. Close to the 2-02 preparation types but
//! independent of them: the adapter converts, the engine stays SQL-shaped.
use chrono::{DateTime, NaiveDate, Utc};
use tokio::time::Instant;
use uuid::Uuid;

/// Expected `journal_meta` identity: admission only for this active generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JournalOrigin {
    pub dataset_id: Uuid,
    pub activation_id: Uuid,
    pub epoch: i32,
}

/// Durability barrier of the response (2-01 S4): after COMMIT, with or
/// without inserts, the engine waits until the synchronous standby flushed
/// `L := pg_current_wal_flush_lsn()` (ADR-0001 §7). The caller may only allow
/// a skip; the engine skips only when its own transaction read a fresh
/// published degradation (global `journal.budget_snapshot`, `mode =
/// 'degraded'`, age ≤ 30 s by the primary clock).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DurabilityBarrier {
    /// Always wait for the standby flush.
    Required,
    /// Skip only under a published degradation seen by the transaction.
    SkipIfPublishedDegraded,
}

impl DurabilityBarrier {
    /// Whether the barrier runs, given what the transaction read.
    pub const fn required(self, published_degraded: bool) -> bool {
        match self {
            Self::Required => true,
            Self::SkipIfPublishedDegraded => !published_degraded,
        }
    }
}

/// What the ACK stands for: the synchronous standby flushed the commit, or
/// the barrier was skipped under a published degradation (one copy).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AckDurability {
    StandbyFlushed,
    PublishedDegraded,
}

/// Event keys of one `(environment_id, source_class)` lookup group.
#[derive(Clone)]
pub struct EventGroup {
    pub environment_id: Uuid,
    pub source_class: i16,
    pub event_ids: Vec<String>,
}

/// Business tags of one `(environment_id, name)` group: tags of every live kid.
#[derive(Clone)]
pub struct BusinessGroup {
    pub environment_id: Uuid,
    pub name: String,
    pub tags: Vec<[u8; 16]>,
}

#[derive(Clone, Default)]
pub struct KeyRequest {
    pub events: Vec<EventGroup>,
    pub businesses: Vec<BusinessGroup>,
}

pub struct WriteRequest {
    /// Monotonic instant of the complete body: BEGIN ≤ 2 s and ACK ≤ 25 s from it.
    pub body_completed: Instant,
    pub origin: JournalOrigin,
    pub keys: KeyRequest,
    pub barrier: DurabilityBarrier,
}

/// Raw stored event key from the fresh READ COMMITTED lookup.
#[derive(Clone, PartialEq, Eq)]
pub struct StoredEventKey {
    pub environment_id: Uuid,
    pub source_class: i16,
    pub event_id: String,
    pub accepted_at: DateTime<Utc>,
    pub organization_id: Uuid,
    pub fp_tag: Vec<u8>,
    pub kid: i16,
    pub fp_v: i16,
    pub cleaner_version: i16,
}

/// Raw stored business key; `kid` is provenance only, never a lookup predicate.
#[derive(Clone, PartialEq, Eq)]
pub struct StoredBusinessKey {
    pub environment_id: Uuid,
    pub name: String,
    pub bk_tag: Vec<u8>,
    pub kid: i16,
    pub accepted_at: DateTime<Utc>,
    pub organization_id: Uuid,
    pub original_event_id: String,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct KeyMatchRows {
    pub events: Vec<StoredEventKey>,
    pub businesses: Vec<StoredBusinessKey>,
}

/// What the resolver sees: the primary timestamp and the matches under locks.
#[derive(Clone, Copy)]
pub struct ResolveInput<'a> {
    pub received_at: DateTime<Utc>,
    pub matches: &'a KeyMatchRows,
}

/// `accepted_at` is not part of any insert: the engine binds the primary
/// `received_at`, so no key or record can carry another timestamp.
#[derive(Clone, PartialEq, Eq)]
pub struct EventKeyInsert {
    pub environment_id: Uuid,
    pub source_class: i16,
    pub event_id: String,
    pub organization_id: Uuid,
    pub fp_tag: [u8; 16],
    pub kid: i16,
    pub fp_v: i16,
    pub cleaner_version: i16,
}

#[derive(Clone, PartialEq, Eq)]
pub struct BusinessKeyInsert {
    pub environment_id: Uuid,
    pub name: String,
    pub bk_tag: [u8; 16],
    pub kid: i16,
    pub organization_id: Uuid,
    pub original_event_id: String,
}

/// Only payload format 1 exists (ADR-0001 §6): compact serde JSON in bytea.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PayloadFormat {
    V1,
}

impl PayloadFormat {
    pub const fn code(self) -> i16 {
        match self {
            Self::V1 => 1,
        }
    }
}

/// One `journal.event` row; `seq`/`txid` come from DEFAULT, `record_bytes`
/// is computed by the engine as `payload.len() + 120`.
#[derive(Clone, PartialEq, Eq)]
pub struct RecordInsert {
    pub organization_id: Uuid,
    pub project_id: Uuid,
    pub environment_id: Uuid,
    pub env_kind: i16,
    pub source_class: i16,
    pub bill_class: i16,
    pub event_id: String,
    pub generation: i64,
    pub analytic_date: NaiveDate,
    pub tariff_rules_version: i32,
    pub schema_version: i16,
    pub cleaner_version: i16,
    pub payload_format: PayloadFormat,
    pub batch_index: i16,
    pub late: bool,
    pub clock_skew: bool,
    pub has_business_key: bool,
    pub payload: Vec<u8>,
}

/// Resolver result: rows to insert and the caller's response payload.
pub struct InsertPlan<O> {
    pub output: O,
    pub event_keys: Vec<EventKeyInsert>,
    pub business_keys: Vec<BusinessKeyInsert>,
    pub records: Vec<RecordInsert>,
}

/// Acknowledgeable result: COMMIT and the durability barrier (or its
/// published-degradation skip) succeeded in time.
pub struct WriteOutcome<O> {
    pub output: O,
    pub received_at: DateTime<Utc>,
    pub records_inserted: usize,
    pub durability: AckDurability,
}

// Event ids, names, tags and payloads never reach Debug output or logs.
fn redacted(f: &mut std::fmt::Formatter<'_>, name: &str) -> std::fmt::Result {
    write!(f, "{name}([redacted])")
}

impl std::fmt::Debug for EventGroup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        redacted(f, "EventGroup")
    }
}

impl std::fmt::Debug for BusinessGroup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        redacted(f, "BusinessGroup")
    }
}

impl std::fmt::Debug for KeyRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        redacted(f, "KeyRequest")
    }
}

impl std::fmt::Debug for WriteRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        redacted(f, "WriteRequest")
    }
}

impl std::fmt::Debug for StoredEventKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        redacted(f, "StoredEventKey")
    }
}

impl std::fmt::Debug for StoredBusinessKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        redacted(f, "StoredBusinessKey")
    }
}

impl std::fmt::Debug for KeyMatchRows {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        redacted(f, "KeyMatchRows")
    }
}

impl std::fmt::Debug for EventKeyInsert {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        redacted(f, "EventKeyInsert")
    }
}

impl std::fmt::Debug for BusinessKeyInsert {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        redacted(f, "BusinessKeyInsert")
    }
}

impl std::fmt::Debug for RecordInsert {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        redacted(f, "RecordInsert")
    }
}

impl std::fmt::Debug for ResolveInput<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        redacted(f, "ResolveInput")
    }
}

impl<O> std::fmt::Debug for InsertPlan<O> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        redacted(f, "InsertPlan")
    }
}

impl<O> std::fmt::Debug for WriteOutcome<O> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        redacted(f, "WriteOutcome")
    }
}

#[cfg(test)]
mod tests {
    use super::DurabilityBarrier;

    #[test]
    fn only_a_published_degradation_skips_an_allowed_barrier() {
        assert!(DurabilityBarrier::Required.required(false));
        assert!(DurabilityBarrier::Required.required(true));
        assert!(DurabilityBarrier::SkipIfPublishedDegraded.required(false));
        assert!(!DurabilityBarrier::SkipIfPublishedDegraded.required(true));
    }
}

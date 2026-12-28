//! Thin `JournalWriter` over [`crate::journal_pg::PgJournalEngine`].
//!
//! The engine owns the transaction. This module only builds the lock request,
//! maps the fresh lookup into the pure resolver, and maps `EngineError::disposition`
//! onto the closed 503 causes. `accepted_at` and `record_bytes` stay with the engine.
use crate::SourceClass as Class;
use crate::decision::resolve_batch;
use crate::journal::{
    BusinessKey, EventKey, JournalWriter, KeyMatches, Persistence, UnavailableReason, VersionedTag,
    WriteError, WriteInput, WriteOutput, WritePlan,
};
use crate::journal_pg::{
    AckDurability, BusinessGroup, BusinessKeyInsert, DurabilityBarrier, EngineError, EventGroup,
    EventKeyInsert, InsertPlan, JournalOrigin, KeyMatchRows, KeyRequest, PayloadFormat,
    PgJournalEngine, Reason, RecordInsert, ResolveInput, StoredBusinessKey, StoredEventKey,
    WriteFailure, WriteOutcome, WriteRequest,
};
use crate::record::{BillClass, JournalRecord};
use origin::OriginCell;
use std::collections::BTreeMap;
use std::sync::Arc;

mod origin;
pub use origin::{EpochError, ExpectedEpoch, verify_epoch};

#[derive(Debug, Clone)]
pub struct PgJournalWriter {
    engine: PgJournalEngine,
    origin: Arc<OriginCell>,
    delta: crate::journal_pg::LocalDelta,
}

struct AckBody {
    output: WriteOutput,
    cleaner_mismatches: usize,
}

impl PgJournalWriter {
    pub fn new(engine: PgJournalEngine, origin: JournalOrigin) -> Self {
        Self {
            delta: engine.delta.clone(),
            engine,
            origin: Arc::new(OriginCell::pinned(origin)),
        }
    }

    /// Loads `journal_meta` on the first write, outside the ingest transaction.
    pub fn pending(engine: PgJournalEngine) -> Self {
        Self::pending_checked(engine, ExpectedEpoch::DevelopmentUnchecked)
    }

    /// As [`Self::pending`], but the origin is pinned only when its epoch is
    /// `expected`. On a mismatch every write answers 503
    /// `authority_inconsistent` with nothing inserted, for the life of the
    /// writer; [`Self::epoch_refusal`] tells readiness why.
    pub fn pending_checked(engine: PgJournalEngine, expected: ExpectedEpoch) -> Self {
        Self {
            delta: engine.delta.clone(),
            engine,
            origin: Arc::new(OriginCell::pending(expected)),
        }
    }

    /// The sticky epoch mismatch, once a write found one.
    pub fn epoch_refusal(&self) -> Option<EpochError> {
        self.origin.refusal()
    }

    /// Same process-local committed overlay shared with admission.
    pub fn local_delta(&self) -> crate::journal_pg::LocalDelta {
        self.delta.clone()
    }

    pub fn engine(&self) -> &PgJournalEngine {
        &self.engine
    }
}

type EngineResult = Result<WriteOutcome<AckBody>, WriteFailure<WriteError>>;

impl JournalWriter for PgJournalWriter {
    async fn write(&self, input: WriteInput) -> Result<WriteOutput, WriteError> {
        respond(self.transact(input).await)
    }
}

impl PgJournalWriter {
    async fn transact(&self, input: WriteInput) -> EngineResult {
        let origin = self
            .origin
            .get(&self.engine)
            .await
            .map_err(WriteFailure::Refused)?;
        let request = WriteRequest {
            body_completed: input.body_completed,
            origin,
            keys: key_request(&input),
            barrier: DurabilityBarrier::SkipIfPublishedDegraded,
        };
        let result = self
            .engine
            .write_observed(request, move |resolved| resolve(&input, resolved))
            .await;
        self.after_engine(result)
    }

    fn after_engine(&self, result: EngineResult) -> EngineResult {
        if let Err(WriteFailure::Engine(EngineError::EpochChanged { actual })) = &result {
            if let Err(error) = self.origin.observe_epoch(*actual) {
                return Err(WriteFailure::Refused(error));
            }
            return Err(WriteFailure::Engine(EngineError::AdmissionClosed));
        }
        result
    }

    /// [`JournalWriter::write`] together with what the engine reported, for
    /// the journal fixtures (E3, E4) that repeat their scenarios through this
    /// adapter and keep their engine-level assertions.
    #[cfg(feature = "test-hooks")]
    pub async fn write_traced(&self, input: WriteInput) -> Traced {
        let result = self.transact(input).await;
        let engine = match &result {
            Ok(outcome) => EngineTrace::Acked {
                received_at: outcome.received_at,
                records_inserted: outcome.records_inserted,
                durability: outcome.durability,
            },
            Err(WriteFailure::Engine(error)) => EngineTrace::Failed(error.clone()),
            Err(WriteFailure::Refused(_)) => EngineTrace::Refused,
        };
        Traced {
            response: respond(result),
            engine,
        }
    }
}

/// The response of one write and the engine outcome it was mapped from.
#[cfg(feature = "test-hooks")]
#[derive(Debug)]
pub struct Traced {
    pub response: Result<WriteOutput, WriteError>,
    pub engine: EngineTrace,
}

#[cfg(feature = "test-hooks")]
#[derive(Debug)]
pub enum EngineTrace {
    Acked {
        received_at: chrono::DateTime<chrono::Utc>,
        records_inserted: usize,
        durability: AckDurability,
    },
    Failed(EngineError),
    /// The resolver or the origin check refused before any engine error.
    Refused,
}

/// The only place the writer counts: after the engine acknowledged the write,
/// so a response that never became an ACK leaves both counters untouched.
fn respond(result: EngineResult) -> Result<WriteOutput, WriteError> {
    match result {
        Ok(outcome) => {
            metrics::counter!("ingest_cleaner_mismatch_total")
                .increment(outcome.output.cleaner_mismatches as u64);
            if outcome.durability == AckDurability::PublishedDegraded {
                metrics::counter!("ingest_degraded_ack_total").increment(1);
            }
            Ok(outcome.output.output)
        }
        Err(WriteFailure::Refused(error)) => Err(error),
        Err(WriteFailure::Engine(error)) => Err(from_engine(&error)),
    }
}

fn resolve(
    input: &WriteInput,
    resolved: ResolveInput<'_>,
) -> Result<InsertPlan<AckBody>, WriteError> {
    let matches = key_matches(resolved.matches)?;
    let plan = resolve_batch(input, resolved.received_at, &matches)?;
    insert_plan(plan, input.tenant.organization_id)
}

fn key_request(input: &WriteInput) -> KeyRequest {
    let source = input.tenant.source_class.code();
    let mut events = Vec::new();
    let mut businesses: BTreeMap<String, Vec<[u8; 16]>> = BTreeMap::new();
    for candidate in input
        .candidates
        .iter()
        .filter(|candidate| candidate.prepared.is_ok())
    {
        if let Some(id) = &candidate.event_id {
            events.push(id.clone());
        }
        let Ok(event) = candidate.prepared.as_ref() else {
            continue;
        };
        let tags = businesses.entry(event.name.clone()).or_default();
        for tag in &event.business_tags {
            if !tags.contains(&tag.tag) {
                tags.push(tag.tag);
            }
        }
    }
    KeyRequest {
        events: vec![EventGroup {
            environment_id: input.tenant.environment_id,
            source_class: source,
            event_ids: events,
        }],
        businesses: businesses
            .into_iter()
            .filter(|(_, tags)| !tags.is_empty())
            .map(|(name, tags)| BusinessGroup {
                environment_id: input.tenant.environment_id,
                name,
                tags,
            })
            .collect(),
    }
}

fn key_matches(rows: &KeyMatchRows) -> Result<KeyMatches, WriteError> {
    let events = rows
        .events
        .iter()
        .map(event_key)
        .collect::<Result<Vec<_>, _>>()?;
    let businesses = rows
        .businesses
        .iter()
        .map(business_key)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(KeyMatches { events, businesses })
}

fn event_key(row: &StoredEventKey) -> Result<EventKey, WriteError> {
    Ok(EventKey {
        environment_id: row.environment_id,
        source_class: Class::from_code(row.source_class).ok_or_else(invalid)?,
        event_id: row.event_id.clone(),
        accepted_at: row.accepted_at,
        fingerprint: tag(row.kid, row.fp_v, row.cleaner_version, &row.fp_tag)?,
    })
}

fn business_key(row: &StoredBusinessKey) -> Result<BusinessKey, WriteError> {
    Ok(BusinessKey {
        environment_id: row.environment_id,
        name: row.name.clone(),
        accepted_at: row.accepted_at,
        original_event_id: row.original_event_id.clone(),
        fingerprint: tag(row.kid, 1, 1, &row.bk_tag)?,
    })
}

fn tag(kid: i16, fp_v: i16, cleaner: i16, bytes: &[u8]) -> Result<VersionedTag, WriteError> {
    let tag: [u8; 16] = bytes.try_into().map_err(|_| invalid())?;
    Ok(VersionedTag {
        kid: u8::try_from(kid).map_err(|_| invalid())?,
        fp_v: u16::try_from(fp_v).map_err(|_| invalid())?,
        cleaner_version: u16::try_from(cleaner).map_err(|_| invalid())?,
        tag,
    })
}

fn insert_plan(
    plan: WritePlan,
    organization_id: uuid::Uuid,
) -> Result<InsertPlan<AckBody>, WriteError> {
    let event_keys = plan
        .event_keys
        .iter()
        .map(|key| event_insert(key, organization_id))
        .collect::<Result<Vec<_>, _>>()?;
    let business_keys = plan
        .business_keys
        .iter()
        .map(|key| business_insert(key, organization_id))
        .collect::<Result<Vec<_>, _>>()?;
    let records = plan
        .records
        .iter()
        .map(record_insert)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(InsertPlan {
        output: AckBody {
            output: plan.output,
            cleaner_mismatches: plan.cleaner_mismatches,
        },
        event_keys,
        business_keys,
        records,
    })
}

fn event_insert(key: &EventKey, organization_id: uuid::Uuid) -> Result<EventKeyInsert, WriteError> {
    Ok(EventKeyInsert {
        environment_id: key.environment_id,
        source_class: key.source_class.code(),
        event_id: key.event_id.clone(),
        organization_id,
        fp_tag: key.fingerprint.tag,
        kid: i16::from(key.fingerprint.kid),
        fp_v: i16::try_from(key.fingerprint.fp_v).map_err(|_| invalid())?,
        cleaner_version: i16::try_from(key.fingerprint.cleaner_version).map_err(|_| invalid())?,
    })
}

fn business_insert(
    key: &BusinessKey,
    organization_id: uuid::Uuid,
) -> Result<BusinessKeyInsert, WriteError> {
    Ok(BusinessKeyInsert {
        environment_id: key.environment_id,
        name: key.name.clone(),
        bk_tag: key.fingerprint.tag,
        kid: i16::from(key.fingerprint.kid),
        organization_id,
        original_event_id: key.original_event_id.clone(),
    })
}

fn record_insert(record: &JournalRecord) -> Result<RecordInsert, WriteError> {
    Ok(RecordInsert {
        organization_id: record.organization_id,
        project_id: record.project_id,
        environment_id: record.environment_id,
        env_kind: env_kind(record.env_kind),
        source_class: record.source_class.code(),
        bill_class: bill_class(record.bill_class),
        event_id: record.event_id.clone(),
        generation: record.generation,
        analytic_date: record.analytic_date,
        tariff_rules_version: i32::try_from(record.tariff_rules_version).map_err(|_| invalid())?,
        schema_version: i16::from(record.schema_version),
        cleaner_version: i16::try_from(record.cleaner_version).map_err(|_| invalid())?,
        payload_format: PayloadFormat::V1,
        batch_index: i16::try_from(record.batch_index).map_err(|_| invalid())?,
        late: record.late,
        clock_skew: record.clock_skew,
        has_business_key: record.has_business_key,
        payload: record.payload.clone(),
    })
}

pub(crate) fn env_kind(kind: crate::journal::EnvKind) -> i16 {
    match kind {
        crate::journal::EnvKind::Production => 1,
        crate::journal::EnvKind::Staging => 2,
    }
}

fn bill_class(class: BillClass) -> i16 {
    match class {
        BillClass::Billable => 1,
        BillClass::Bot => 2,
        BillClass::Diagnostic => 3,
    }
}

fn invalid() -> WriteError {
    WriteError::unavailable(
        UnavailableReason::InvalidWriteInput,
        Persistence::NotWritten,
    )
}

fn from_engine(error: &EngineError) -> WriteError {
    let disposition = error.disposition();
    WriteError::unavailable(
        reason(disposition.reason),
        persistence(disposition.persistence),
    )
}

fn reason(reason: Reason) -> UnavailableReason {
    match reason {
        Reason::EventIdRace => UnavailableReason::EventIdRace,
        Reason::BusinessKeyRace => UnavailableReason::BusinessKeyRace,
        Reason::LsnBarrier => UnavailableReason::LsnBarrier,
        Reason::InvalidWriteInput => UnavailableReason::InvalidWriteInput,
        Reason::BeginDeadline => UnavailableReason::BeginDeadline,
        Reason::PoolExhausted => UnavailableReason::PoolExhausted,
        Reason::RoleTimeout => UnavailableReason::RoleTimeout,
        Reason::DdlLockTimeout => UnavailableReason::DdlLockTimeout,
        Reason::AckDeadline => UnavailableReason::AckDeadline,
        Reason::CommitUnknown => UnavailableReason::CommitUnknown,
        Reason::ReplicaWait => UnavailableReason::ReplicaWait,
        Reason::CrashRecovery => UnavailableReason::CrashRecovery,
        Reason::NoPrimary => UnavailableReason::NoPrimary,
        Reason::DedupKeyStore => UnavailableReason::DedupKeyStore,
        Reason::SessionInvariant => UnavailableReason::SessionInvariant,
        Reason::PartitionMissing => UnavailableReason::PartitionMissing,
        Reason::AdmissionClosed => UnavailableReason::AdmissionClosed,
    }
}

fn persistence(persistence: crate::journal_pg::Persistence) -> Persistence {
    match persistence {
        crate::journal_pg::Persistence::NotWritten => Persistence::NotWritten,
        crate::journal_pg::Persistence::Unknown => Persistence::Unknown,
        crate::journal_pg::Persistence::CommittedWithoutAck => Persistence::CommittedWithoutAck,
    }
}

#[cfg(test)]
mod tests;

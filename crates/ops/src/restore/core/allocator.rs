//! Idempotent allocator over journal-pg (ADR-0001 §4а): register → (target
//! eligible) → consume → fence, drain, promote ([`super::promote_actor`]) → reserve → CP readback →
//! publish → target active. Every step re-reads the meta row and the host
//! record and continues from where a crash left them; an exact retry writes
//! nothing new and nothing is reset.

use std::future::Future;

use serde_json::Value;
use uuid::Uuid;

use super::host_record::{
    self, Eligibility, HostRecord, HostRecords, RecordError, Refused, Slot, State, parse_lsn,
};

/// `journal_meta.phase`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Pending,
    Active,
}

/// The meta row as `failover` reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Meta {
    pub dataset: Uuid,
    pub generation: i32,
    pub activation: Uuid,
    pub phase: Phase,
    pub active_slot: Slot,
    pub incarnation: Uuid,
    pub designated_target: Option<Slot>,
    pub target_incarnation: Option<Uuid>,
    pub assignment: Option<Uuid>,
    pub operation: Option<Uuid>,
}

/// A refused or failed step. Static codes only, never SQL or parameters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AllocatorError {
    /// journal-pg refused or failed: `permission_denied`, `cas_refused`, …
    Journal(&'static str),
    Record(&'static str),
    Refused(&'static str),
}

impl std::fmt::Display for AllocatorError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Journal(code) => write!(formatter, "journal_allocator_failed {code}"),
            Self::Record(code) | Self::Refused(code) => {
                write!(formatter, "journal_allocator_refused {code}")
            }
        }
    }
}

impl std::error::Error for AllocatorError {}

impl From<RecordError> for AllocatorError {
    fn from(error: RecordError) -> Self {
        Self::Record(match error {
            RecordError::Busy => "host_record_busy",
            RecordError::Corrupt => "host_record_corrupt",
            RecordError::Io(_) => "host_record_io",
        })
    }
}

impl From<Refused> for AllocatorError {
    fn from(refused: Refused) -> Self {
        Self::Refused(match refused {
            Refused::WrongState(code) => code,
            Refused::Conflict => "host_record_conflict",
            Refused::Exhausted => "generation_exhausted",
        })
    }
}

/// The active writer, as the actual `failover` login.
pub trait JournalPrimary {
    fn meta(&mut self) -> impl Future<Output = Result<Meta, AllocatorError>> + Send;
    fn register_candidate(
        &mut self,
        parent: &Meta,
        expected_assignment: Option<Uuid>,
        target: Slot,
        target_incarnation: Uuid,
        assignment: Uuid,
    ) -> impl Future<Output = Result<(), AllocatorError>> + Send;
    /// `pg_current_wal_flush_lsn()` after the registration COMMIT.
    fn flush_lsn(&mut self) -> impl Future<Output = Result<String, AllocatorError>> + Send;
    fn reserve(
        &mut self,
        parent_generation: i32,
        parent_activation: Uuid,
        assignment: Uuid,
        operation: Uuid,
        evidence: &Value,
    ) -> impl Future<Output = Result<i32, AllocatorError>> + Send;
    fn publish(
        &mut self,
        child: i32,
        operation: Uuid,
    ) -> impl Future<Output = Result<(), AllocatorError>> + Send;
}

/// The candidate standby, read-only.
pub trait JournalTarget {
    /// `true` once the target replayed at least `lsn`; `false` at its deadline.
    fn await_replay(
        &mut self,
        lsn: u64,
    ) -> impl Future<Output = Result<bool, AllocatorError>> + Send;
    fn meta(&mut self) -> impl Future<Output = Result<Meta, AllocatorError>> + Send;
}

/// The control-plane side between reserve and publish (ledger/mirror readbacks, S22/S23).
pub trait ControlPlaneReadback {
    fn verified(
        &mut self,
        child: &Reserved,
    ) -> impl Future<Output = Result<bool, AllocatorError>> + Send;
}

/// A new candidate on a fresh target volume.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub target: Slot,
    pub target_incarnation: Uuid,
    pub assignment: Uuid,
    /// The previous candidate's assignment when it is being replaced (after its retirement and fence).
    pub expected_assignment: Option<Uuid>,
    /// The dataset's e1 receipt digest, from the active writer's record.
    pub receipt_sha256: String,
}

/// A reserved child generation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reserved {
    pub dataset: Uuid,
    pub generation: i32,
    pub activation: Uuid,
    pub operation: Uuid,
}

/// Register the candidate, prove the target replayed the COMMIT, and only
/// then write its `eligible` record. A failed step leaves no record.
pub async fn register(
    primary: &mut impl JournalPrimary,
    target: &mut impl JournalTarget,
    record: &impl HostRecords,
    candidate: &Candidate,
) -> Result<HostRecord, AllocatorError> {
    let existing = record.read_record().await?;
    let parent = primary.meta().await?;
    if parent.phase != Phase::Active {
        return Err(AllocatorError::Refused("parent_not_active"));
    }
    if let Some(current) = &existing {
        // Exact retry after the record was written: the proof already holds.
        let proof = eligibility(
            &parent,
            candidate,
            current.registered_lsn.clone().unwrap_or_default(),
        );
        return Ok(host_record::eligible(Some(current), &proof)?);
    }
    primary
        .register_candidate(
            &parent,
            candidate.expected_assignment,
            candidate.target,
            candidate.target_incarnation,
            candidate.assignment,
        )
        .await?;
    let lsn_text = primary.flush_lsn().await?;
    let lsn = parse_lsn(&lsn_text).ok_or(AllocatorError::Journal("lsn_parse"))?;
    if !target.await_replay(lsn).await? {
        return Err(AllocatorError::Refused("target_replay_timeout"));
    }
    let seen = target.meta().await?;
    let readback = (
        seen.dataset,
        seen.generation,
        seen.activation,
        seen.designated_target,
        seen.target_incarnation,
        seen.assignment,
    );
    let wanted = (
        parent.dataset,
        parent.generation,
        parent.activation,
        Some(candidate.target),
        Some(candidate.target_incarnation),
        Some(candidate.assignment),
    );
    if readback != wanted {
        return Err(AllocatorError::Refused("target_readback_mismatch"));
    }
    let eligible = host_record::eligible(None, &eligibility(&parent, candidate, lsn_text))?;
    record.replace_record(&eligible).await?;
    Ok(eligible)
}

fn eligibility(parent: &Meta, candidate: &Candidate, registered_lsn: String) -> Eligibility {
    Eligibility {
        slot: candidate.target,
        dataset: parent.dataset,
        target_incarnation: candidate.target_incarnation,
        parent_generation: parent.generation,
        parent_activation: parent.activation,
        assignment: candidate.assignment,
        receipt_sha256: candidate.receipt_sha256.clone(),
        registered_lsn,
    }
}

fn assigned_to(meta: &Meta, current: &HostRecord) -> bool {
    meta.phase == Phase::Active
        && meta.dataset == current.dataset
        && meta.generation == current.generation
        && meta.activation == current.activation
        && meta.assignment == current.assignment
        && meta.designated_target == Some(current.slot)
        && meta.target_incarnation == Some(current.volume_incarnation)
}

fn matches_child(meta: &Meta, current: &HostRecord, child: i32, operation: Uuid) -> bool {
    meta.dataset == current.dataset
        && meta.generation == child
        && meta.operation == Some(operation)
        && meta.active_slot == current.slot
        && meta.incarnation == current.volume_incarnation
}

/// `eligible → consuming(operation)`, durable, after checking the primary
/// still carries this exact assignment.
pub async fn consume(
    primary: &mut impl JournalPrimary,
    record: &impl HostRecords,
    operation: Uuid,
) -> Result<HostRecord, AllocatorError> {
    let current = record
        .read_record()
        .await?
        .ok_or(AllocatorError::Refused("host_record_missing"))?;
    if matches!(current.state, State::Eligible | State::Consuming) {
        let meta = primary.meta().await?;
        if !assigned_to(&meta, &current) {
            return Err(AllocatorError::Refused("assignment_not_current"));
        }
    }
    let consuming = host_record::consume(&current, operation)?;
    if consuming != current {
        record.replace_record(&consuming).await?;
    }
    Ok(consuming)
}

/// reserve → CP readback → publish → `active`. Resumes after a crash at any
/// point: a reserved child is not reserved again, a published one is not
/// published again, and an unverified CP readback stops before publish.
pub async fn allocate(
    primary: &mut impl JournalPrimary,
    control_plane: &mut impl ControlPlaneReadback,
    record: &impl HostRecords,
    evidence: &Value,
) -> Result<HostRecord, AllocatorError> {
    let current = record
        .read_record()
        .await?
        .ok_or(AllocatorError::Refused("host_record_missing"))?;
    let (Some(operation), Some(assignment)) = (current.operation, current.assignment) else {
        return Err(AllocatorError::Refused(host_record::state_code(
            current.state,
        )));
    };
    if current.state == State::Active {
        let meta = primary.meta().await?;
        return if host_record::is_activated(&current, operation, meta.activation)
            && meta.phase == Phase::Active
            && matches_child(&meta, &current, current.generation, operation)
        {
            Ok(current)
        } else {
            Err(AllocatorError::Refused("host_record_conflict"))
        };
    }
    if current.state != State::Consuming {
        return Err(AllocatorError::Refused(host_record::state_code(
            current.state,
        )));
    }
    let child = current
        .child_generation
        .ok_or(AllocatorError::Refused("host_record_conflict"))?;
    let mut meta = primary.meta().await?;
    if meta.generation == current.generation && meta.phase == Phase::Active {
        if !assigned_to(&meta, &current) {
            return Err(AllocatorError::Refused("assignment_not_current"));
        }
        let reserved = primary
            .reserve(
                current.generation,
                current.activation,
                assignment,
                operation,
                evidence,
            )
            .await?;
        if reserved != child {
            return Err(AllocatorError::Refused("reserved_generation_mismatch"));
        }
        meta = primary.meta().await?;
    }
    if !matches_child(&meta, &current, child, operation) || meta.activation == current.activation {
        return Err(AllocatorError::Refused("lineage_conflict"));
    }
    if meta.phase == Phase::Pending {
        let reserved = Reserved {
            dataset: meta.dataset,
            generation: child,
            activation: meta.activation,
            operation,
        };
        if !control_plane.verified(&reserved).await? {
            return Err(AllocatorError::Refused("control_plane_readback_pending"));
        }
        primary.publish(child, operation).await?;
        meta = primary.meta().await?;
        if meta.phase != Phase::Active
            || meta.activation != reserved.activation
            || !matches_child(&meta, &current, child, operation)
        {
            return Err(AllocatorError::Refused("publish_readback_mismatch"));
        }
    }
    let active = host_record::activate(&current, operation, meta.activation)?;
    record.replace_record(&active).await?;
    Ok(active)
}

#[cfg(test)]
#[path = "allocator_tests.rs"]
mod tests;

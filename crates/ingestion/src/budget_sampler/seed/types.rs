//! Closed, operation-bound values crossing the restore producer boundary.
use chrono::{DateTime, Timelike, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_STORE_BYTES: u64 = 1024 * 1024 * 1024;
pub const MAX_BUFFER_BYTES: usize = 8 * 1024 * 1024;
pub const PAGE_ROWS: i64 = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Origin {
    pub dataset_id: Uuid,
    pub activation_id: Uuid,
    pub epoch: i32,
}

impl Origin {
    pub fn validate(self) -> Result<(), Closed> {
        if self.dataset_id.is_nil()
            || self.activation_id.is_nil()
            || !(1..=8_388_607).contains(&self.epoch)
        {
            return Err(Closed::Provenance);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Position {
    pub txid: u64,
    pub seq: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cursor {
    pub origin: Origin,
    /// Explicit paired bottom; neither a sentinel nor a partially NULL tuple.
    pub position: Option<Position>,
}

impl Cursor {
    pub fn validate(self) -> Result<(), Closed> {
        self.origin.validate()?;
        if self.position.is_some_and(|p| {
            p.txid == 0 || p.seq < 1 || p.seq > i64::from(self.origin.epoch) * 1_099_511_627_776
        }) {
            return Err(Closed::Provenance);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrganizationScope {
    All,
    One(Uuid),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scope {
    pub organization: OrganizationScope,
    pub from_hour: DateTime<Utc>,
    pub to_hour: DateTime<Utc>,
}

impl Scope {
    pub fn validate(&self) -> Result<(), Closed> {
        let duration = self.to_hour - self.from_hour;
        if !is_hour(self.from_hour)
            || !is_hour(self.to_hour)
            || duration.num_seconds() <= 0
            || duration.num_hours() > 1488
        {
            return Err(Closed::Scope);
        }
        if matches!(self.organization, OrganizationScope::One(id) if id.is_nil()) {
            return Err(Closed::Scope);
        }
        Ok(())
    }
    pub fn contains(&self, key: &QuotaKey) -> bool {
        key.hour >= self.from_hour
            && key.hour < self.to_hour
            && match self.organization {
                OrganizationScope::All => true,
                OrganizationScope::One(id) => id == key.organization_id,
            }
    }
}

pub fn is_hour(at: DateTime<Utc>) -> bool {
    at.minute() == 0 && at.second() == 0 && at.nanosecond() == 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    SeedSource,
    SeedInput,
    SeedOverlap,
    SeedGapActuals,
    SeedVerification,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub version: u8,
    pub kind: ArtifactKind,
    pub operation_id: Uuid,
    pub target: Origin,
    pub scope: Scope,
}

impl Binding {
    pub fn validate(&self) -> Result<(), Closed> {
        if self.version != 1 || self.operation_id.is_nil() {
            return Err(Closed::Envelope);
        }
        self.target.validate()?;
        self.scope.validate()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    pub binding: Binding,
    pub cursor: Cursor,
    pub row_count: u64,
    pub byte_count: u64,
    pub sha256: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub receipt_id: Uuid,
    pub envelope: Envelope,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuotaKey {
    pub organization_id: Uuid,
    pub project_id: Uuid,
    pub env_kind: i16,
    pub source_class: i16,
    pub bill_class: i16,
    pub hour: DateTime<Utc>,
}

impl QuotaKey {
    pub fn validate(&self) -> Result<(), Closed> {
        if self.organization_id.is_nil()
            || self.project_id.is_nil()
            || !(1..=2).contains(&self.env_kind)
            || !(1..=2).contains(&self.source_class)
            || !(1..=3).contains(&self.bill_class)
            || !is_hour(self.hour)
        {
            return Err(Closed::Dimensions);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuotaRow {
    pub key: QuotaKey,
    pub count: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetainedRow {
    pub position: Position,
    pub quota: QuotaRow,
}

/// Supplied by the trusted restore CLI after ordinary-bound validation, before archive.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceContext {
    pub ordinary_certificate_id: Uuid,
    pub cp_cursor: Cursor,
    pub frozen_cut: Cursor,
    /// Exact true-hourly body for a folded/previously seeded source. Hash alone is insufficient.
    pub hourly_body: Option<Receipt>,
    /// Full immutable input of the previous verified seed, for folded-row provenance.
    pub prior_input_body: Option<Receipt>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Operation {
    pub operation_id: Uuid,
    pub target: Origin,
    pub scope: Scope,
    pub source: SourceContext,
}

impl Operation {
    pub fn binding(&self, kind: ArtifactKind) -> Binding {
        Binding {
            version: 1,
            kind,
            operation_id: self.operation_id,
            target: self.target,
            scope: self.scope.clone(),
        }
    }
    pub fn validate(&self) -> Result<(), Closed> {
        self.binding(ArtifactKind::SeedSource).validate()?;
        self.source.cp_cursor.validate()?;
        self.source.frozen_cut.validate()?;
        if self.source.ordinary_certificate_id.is_nil()
            || self.source.cp_cursor.origin != self.source.frozen_cut.origin
            || self.source.cp_cursor.position > self.source.frozen_cut.position
            || self.target.dataset_id != self.source.cp_cursor.origin.dataset_id
        {
            return Err(Closed::Provenance);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FinalLedgerReceipt {
    pub receipt_id: Uuid,
    pub operation_id: Uuid,
    pub target: Origin,
    pub cursor: Cursor,
    /// SHA256 over the ordered, canonical CP quota rows (including environment identity).
    pub counts_sha256: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LedgerRow {
    pub environment_id: Uuid,
    pub window_start: DateTime<Utc>,
    pub quota: QuotaRow,
}

impl LedgerRow {
    pub fn validate(&self) -> Result<(), Closed> {
        self.quota.key.validate()?;
        let hour = self
            .window_start
            .with_minute(0)
            .and_then(|v| v.with_second(0))
            .and_then(|v| v.with_nanosecond(0))
            .ok_or(Closed::Dimensions)?;
        if self.environment_id.is_nil() || hour != self.quota.key.hour {
            return Err(Closed::Dimensions);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Marker {
    pub operation_id: Uuid,
    pub target: Origin,
    pub source_sha256: [u8; 32],
    pub input_sha256: [u8; 32],
    pub cut: Cursor,
    pub ledger_final_receipt_id: Uuid,
    pub verified: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Verified(Marker),
    AlreadyVerified(Marker),
    Closed(Closed),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Closed {
    #[error("seed_database")]
    Database,
    #[error("seed_not_leader")]
    NotLeader,
    #[error("seed_session")]
    Session,
    #[error("seed_scope")]
    Scope,
    #[error("seed_provenance")]
    Provenance,
    #[error("seed_dimensions")]
    Dimensions,
    #[error("seed_envelope")]
    Envelope,
    #[error("seed_partial")]
    Partial,
    #[error("seed_conflict")]
    Conflict,
    #[error("seed_cap")]
    Cap,
    #[error("seed_folded_only")]
    FoldedOnly,
    #[error("seed_pending_overlap")]
    PendingOverlap,
    #[error("seed_coverage")]
    Coverage,
    #[error("seed_count_overflow")]
    CountOverflow,
    #[error("seed_source_changed")]
    SourceChanged,
    #[error("seed_final_receipt")]
    FinalReceipt,
    #[error("seed_cp_unavailable")]
    CpUnavailable,
    /// The CP has no ledger_cursor: a seed only follows a restore with a ledger.
    #[error("seed_ledger_cursor_missing")]
    LedgerCursorMissing,
    /// The buffered CP snapshot plus journal suffix exceed one artifact file.
    #[error("seed_input_too_large")]
    InputTooLarge,
    /// quota_seed was cancelled (57014): by its own 30 s statement timeout or
    /// by an operator. Neither is retried automatically.
    #[error("seed_cp_statement_aborted")]
    CpStatementAborted,
    /// The CP stayed unavailable for every allowed attempt.
    #[error("seed_cp_retries_exhausted")]
    CpRetriesExhausted,
    #[error("seed_retry_too_soon")]
    RetryTooSoon,
    #[error("seed_injected_crash")]
    InjectedCrash,
}

/// Producer events for the operator; the trusted CLI (4-07) logs them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SeedEvent {
    /// The producer has waited for the control plane longer than five minutes.
    CpWaitingTooLong,
    /// ROLLBACK after a refusal failed; the refusal's own reason was kept.
    /// SQLSTATE only, never the driver text.
    RollbackFailed { sqlstate: Option<String> },
}

impl SeedEvent {
    pub const fn code(&self) -> &'static str {
        match self {
            Self::CpWaitingTooLong => "budget_sampler_seed_cp_waiting_too_long",
            Self::RollbackFailed { .. } => "budget_sampler_seed_rollback_failed",
        }
    }
    /// Paging level, as the sampler's own seed-wait event.
    pub const fn level(&self) -> &'static str {
        match self {
            Self::CpWaitingTooLong | Self::RollbackFailed { .. } => "error",
        }
    }
}

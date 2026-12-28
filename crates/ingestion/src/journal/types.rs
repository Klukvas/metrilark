use super::{IngestContext, PreparedEvent, UnavailableReason, VisitorInput};
use crate::{Rejection, SourceClass, retry::RetryClass};
use chrono::{DateTime, Utc};
use std::sync::Arc;
use tokio::time::Instant;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnvKind {
    Production,
    Staging,
}
/// Constructed from resolved credentials, never from submitted event fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthorizedTenant {
    pub organization_id: Uuid,
    pub project_id: Uuid,
    pub environment_id: Uuid,
    pub env_kind: EnvKind,
    pub source_class: SourceClass,
    pub generation: i64,
}

#[derive(Clone)]
pub struct WriteInput {
    /// Captured immediately after the complete body, before parsing.
    pub body_completed: Instant,
    pub tenant: AuthorizedTenant,
    pub context: Arc<IngestContext>,
    pub visitor_input: VisitorInput,
    /// Ordered original array positions, including pre-journal refusals.
    pub candidates: Vec<Candidate>,
    /// Set only for a request that reserved a diagnostic token (3-06).
    pub diagnostic: bool,
}
impl std::fmt::Debug for WriteInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WriteInput([redacted])")
    }
}
#[derive(Clone)]
pub struct Candidate {
    pub index: u16,
    pub event_id: Option<String>,
    pub prepared: Result<PreparedEvent, Rejection>,
}
impl std::fmt::Debug for Candidate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Candidate([redacted])")
    }
}
#[derive(Clone, PartialEq, Eq)]
pub struct WriteOutput {
    pub events: Vec<EventResult>,
}
#[derive(Clone, PartialEq, Eq)]
pub struct EventResult {
    pub index: u16,
    pub event_id: Option<String>,
    pub outcome: EventOutcome,
}
#[derive(Clone, PartialEq, Eq)]
pub enum EventOutcome {
    Accepted {
        accepted_at: DateTime<Utc>,
        late: bool,
        clock_skew: bool,
    },
    Duplicate {
        accepted_at: DateTime<Utc>,
        original_event_id: Option<String>,
        business_key_duplicate: bool,
    },
    Conflict,
    /// An engagement signal answered but not written: the side pool is filling
    /// up (ADR-0011). The HTTP layer decides it; a writer never returns it.
    Shed,
    Rejected(Rejection),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RefusalCode {
    #[error("rate_limited")]
    RateLimited,
    #[error("quota_exceeded")]
    QuotaExceeded,
    #[error("project_unavailable")]
    ProjectUnavailable,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Persistence {
    NotWritten,
    Unknown,
    CommittedWithoutAck,
}
/// Closed error taxonomy: never wrap a driver error or submitted value here.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WriteError {
    #[error("{code}")]
    Refused { code: RefusalCode, retry_after: u16 },
    #[error("temporarily_unavailable:{reason:?}")]
    Unavailable {
        reason: UnavailableReason,
        persistence: Persistence,
    },
}
impl WriteError {
    pub fn unavailable(reason: UnavailableReason, persistence: Persistence) -> Self {
        Self::Unavailable {
            reason,
            persistence,
        }
    }
    /// The retry class always derives from the cause; no producer chooses it.
    pub fn retry_class(&self) -> Option<RetryClass> {
        match self {
            Self::Unavailable { reason, .. } => Some(reason.class()),
            Self::Refused { .. } => None,
        }
    }
}

/// HMAC values have no printable Debug representation.
#[derive(Clone, PartialEq, Eq)]
pub struct VersionedTag {
    pub kid: u8,
    pub fp_v: u16,
    pub cleaner_version: u16,
    pub tag: [u8; 16],
}
impl std::fmt::Debug for VersionedTag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("VersionedTag([redacted])")
    }
}
#[derive(Clone)]
pub struct EventKey {
    pub environment_id: Uuid,
    pub source_class: SourceClass,
    pub event_id: String,
    pub accepted_at: DateTime<Utc>,
    pub fingerprint: VersionedTag,
}
#[derive(Clone)]
pub struct BusinessKey {
    pub environment_id: Uuid,
    pub name: String,
    pub accepted_at: DateTime<Utc>,
    pub original_event_id: String,
    pub fingerprint: VersionedTag,
}
impl std::fmt::Debug for BusinessKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BusinessKey([redacted])")
    }
}
/// Owned immutable rows from the writer's fresh READ COMMITTED lookup.
#[derive(Clone, Debug, Default)]
pub struct KeyMatches {
    pub events: Vec<EventKey>,
    pub businesses: Vec<BusinessKey>,
}
#[derive(Debug)]
pub struct WritePlan {
    pub cleaner_mismatches: usize,
    pub output: WriteOutput,
    pub records: Vec<crate::record::JournalRecord>,
    pub event_keys: Vec<EventKey>,
    pub business_keys: Vec<BusinessKey>,
}

impl std::fmt::Debug for WriteOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WriteOutput([redacted])")
    }
}

impl std::fmt::Debug for EventResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EventResult([redacted])")
    }
}

impl std::fmt::Debug for EventOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EventOutcome([redacted])")
    }
}

impl std::fmt::Debug for EventKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EventKey([redacted])")
    }
}

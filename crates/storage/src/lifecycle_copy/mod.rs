//! The `lifecycle/` copy of lifecycle events in object storage (ADR-0007 п. 11).
//!
//! A cancel commits only after its `cancelled` object is written. The writer is
//! a trait so the cancel path is tested against a fake and the real S3 client
//! (aws-sdk-s3, ADR-0009) stays behind this crate. Errors carry stable codes
//! only: the configuration, the client and an error's source are never logged.
//! The runner also writes `registry/` objects and reads both prefixes back
//! through [`CopyStore`] (4-06 S13, D-12). `registry reconcile` reads the
//! first version of each key through [`CopyHistory`] (4-07 S11).
mod history;
mod registry;
mod s3;
mod store;

pub use history::{
    CopyHistory, FirstObject, HistoryFuture, HistoryPrefix, ObjectVersion, first_versions,
};
pub use registry::RegistryEntry;
pub use s3::{S3Copy, S3CopySettings};
pub use store::{CopyPrefix, CopyStore, GetFuture, ListFuture, OBJECT_LIMIT, Written, write_once};

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;
use uuid::Uuid;

/// The whole PUT, retries included, ends within this (ADR-0007 п. 11).
pub const PUT_BUDGET: Duration = Duration::from_secs(5);

/// Why a copy write failed. Every kind leaves the cancel uncommitted; the kinds
/// differ for operators only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CopyError {
    /// 409 or 412: an object already sits under the key.
    #[error("lifecycle_copy_precondition")]
    Precondition,
    /// 401 or 403: the key or its rights are wrong.
    #[error("lifecycle_copy_auth")]
    Auth,
    /// Timeout or a connection that broke after the request may have left:
    /// the object may or may not exist.
    #[error("lifecycle_copy_outcome_unknown")]
    OutcomeUnknown,
    /// The request never reached the server (refused, unresolvable).
    #[error("lifecycle_copy_unreachable")]
    Unreachable,
    /// 5xx after the last allowed attempt.
    #[error("lifecycle_copy_service")]
    Service,
    /// Any other refusal, or a request that could not be built.
    #[error("lifecycle_copy_rejected")]
    Rejected,
    /// The key already holds other bytes: the copy and the control plane
    /// disagree, which no retry fixes.
    #[error("lifecycle_copy_conflict")]
    Conflict,
}
impl CopyError {
    pub fn code(self) -> &'static str {
        match self {
            CopyError::Precondition => "lifecycle_copy_precondition",
            CopyError::Auth => "lifecycle_copy_auth",
            CopyError::OutcomeUnknown => "lifecycle_copy_outcome_unknown",
            CopyError::Unreachable => "lifecycle_copy_unreachable",
            CopyError::Service => "lifecycle_copy_service",
            CopyError::Rejected => "lifecycle_copy_rejected",
            CopyError::Conflict => "lifecycle_copy_conflict",
        }
    }
}

pub type PutFuture<'a> = Pin<Box<dyn Future<Output = Result<(), CopyError>> + Send + 'a>>;

/// Writes one immutable object of the `lifecycle/` prefix.
pub trait LifecycleCopy: std::fmt::Debug + Send + Sync {
    fn put<'a>(&'a self, key: &'a str, body: Vec<u8>) -> PutFuture<'a>;
}

/// One lifecycle event as the copy stores it: identifiers and time only, no
/// names, addresses or other personal data (ADR-0007 п. 11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyEvent {
    pub lifecycle_seq: i64,
    /// `None` for an account deletion, which has no job (finding m3-39).
    pub deletion_job_id: Option<Uuid>,
    pub target_kind: String,
    pub target_id: Uuid,
    pub event: String,
    pub at: chrono::DateTime<chrono::Utc>,
}
impl CopyEvent {
    /// `lifecycle/{lifecycle_seq}-{deletion_job_id}-{event}.json`; uniqueness
    /// comes from `lifecycle_seq`, which a rolled-back cancel burns. An event
    /// without a job keeps the key's shape with the nil UUID; its body says null.
    pub fn key(&self) -> String {
        format!(
            "lifecycle/{}-{}-{}.json",
            self.lifecycle_seq,
            self.deletion_job_id.unwrap_or(Uuid::nil()),
            self.event
        )
    }
    pub fn body(&self) -> Vec<u8> {
        serde_json::json!({
            "lifecycle_seq": self.lifecycle_seq,
            "deletion_job_id": self.deletion_job_id.map(|job| job.to_string()),
            "target": {"kind": self.target_kind, "id": self.target_id.to_string()},
            "event": self.event,
            "at": self.at,
        })
        .to_string()
        .into_bytes()
    }
}

/// A `lifecycle/` key read back: the runner's copy checks need only the
/// number, the job and the event, all of which the key carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LifecycleKey {
    pub lifecycle_seq: i64,
    pub deletion_job_id: Uuid,
    pub event: String,
}

impl LifecycleKey {
    /// `None` for anything [`CopyEvent::key`] would not have written.
    pub fn parse(key: &str) -> Option<Self> {
        let name = key.strip_prefix("lifecycle/")?.strip_suffix(".json")?;
        let (seq, rest) = name.split_once('-')?;
        // A UUID is 36 characters with its own dashes; the event follows it.
        let job = rest.get(..36)?;
        let event = rest.get(36..)?.strip_prefix('-')?;
        let parsed = Self {
            lifecycle_seq: seq.parse().ok().filter(|seq: &i64| *seq >= 1)?,
            deletion_job_id: Uuid::parse_str(job).ok()?,
            event: event.to_owned(),
        };
        matches!(parsed.event.as_str(), "scheduled" | "cancelled" | "deleted").then_some(parsed)
    }

    /// The key [`CopyEvent::key`] writes for this event.
    pub fn key(&self) -> String {
        format!(
            "lifecycle/{}-{}-{}.json",
            self.lifecycle_seq, self.deletion_job_id, self.event
        )
    }
}

/// The `at` of a stored event body, checked against its key.
pub fn event_at(key: &LifecycleKey, body: &[u8]) -> Option<chrono::DateTime<chrono::Utc>> {
    #[derive(serde::Deserialize)]
    struct Body {
        lifecycle_seq: i64,
        deletion_job_id: Option<Uuid>,
        event: String,
        at: chrono::DateTime<chrono::Utc>,
    }
    let body: Body = serde_json::from_slice(body).ok()?;
    let same = body.lifecycle_seq == key.lifecycle_seq
        && body.deletion_job_id == Some(key.deletion_job_id)
        && body.event == key.event;
    same.then_some(body.at)
}

#[cfg(test)]
mod store_tests;
#[cfg(test)]
mod tests;

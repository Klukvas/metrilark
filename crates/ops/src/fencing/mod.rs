//! The operator adapter of a journal failover and of a slot rejoin (4-08
//! S19; ADR-0001 §4 steps 3–11, §4а). It drives the shared 4-07 core
//! (`restore::core`: allocator, host record, local promote actor, seed
//! steps) and adds what only the operator's side has: the provider fence of
//! the old writer, the stop of applications and pools, the post-promotion
//! proof capture with its cap, and the rebuild of a retired slot.
//!
//! No SQL here (decision 2026-12-17 (3)): journal SQL stays in
//! `restore::journal`, and every outside effect is a trait. Until O-1/O-9
//! the provider and application adapters exist only as the fake of the
//! tests; that is no proof of production infrastructure.
//!
//! * [`provider`]: fence the old writer and prove it by a provider readback.
//! * [`drain`]: stop applications and pools; their cached sessions end with
//!   them (decision 2026-12-17 (4): no `pg_signal_backend` grant).
//! * [`operator`]: consume → hold → fence → drain → promote → proof capture
//!   → close the sampler session → reserve/publish → ledger → seed → admission.
//! * [`rejoin`]: fence → retire → snapshot → wipe → fresh base backup →
//!   register; [`snapshot`] keeps the retired record across the wipe.

pub mod actor;
pub mod drain;
/// Decision D5: fences nothing, so it exists only in a `fake-providers`
/// build (and in this crate's own tests).
#[cfg(any(test, feature = "fake-providers"))]
pub mod dry_run;
pub mod evidence;
pub mod hosts;
pub mod node;
pub mod node_hosts;
pub mod node_step;
pub mod operator;
pub mod provider;
pub mod record_session;
pub mod record_wire;
pub mod rejoin;
mod seed_session;
pub mod snapshot;
pub mod tags;

#[cfg(test)]
pub(crate) mod fake;
#[cfg(test)]
pub(crate) mod sim_node;

use std::time::Duration;

use crate::restore::core::allocator::AllocatorError;
use crate::restore::core::host_record::RecordError;
use crate::restore::core::promote_actor::PromoteError;
use crate::restore::core::seed::SeedRefused;
use metrilark_ingestion::budget_sampler::seed::Closed;

/// How long one outside call may take before the procedure stops it and
/// reads back instead (review of S19b, item 5). The values live here, not
/// in the adapters, so no adapter can run without them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Deadlines {
    /// One provider request: firewall, WireGuard, DNS, Tang and power
    /// changes of one node through the provider APIs.
    pub provider_call: Duration,
    /// One provider readback.
    pub readback: Duration,
    /// Each drain step: stop applications, close pools, count sessions.
    pub drain_step: Duration,
    /// The post-promotion proof: capture, copy (≤ 256 MiB) and readback.
    pub capture: Duration,
}

impl Deadlines {
    pub const PRODUCTION: Self = Self {
        provider_call: Duration::from_secs(5 * 60),
        readback: Duration::from_secs(60),
        drain_step: Duration::from_secs(2 * 60),
        capture: Duration::from_secs(20 * 60),
    };
}

/// Why an operator procedure stopped. Static codes only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stopped {
    /// A step failed without a verdict: run the same operation again; every
    /// step reads back before it writes.
    Retry(&'static str),
    /// CLOSED: this operation cannot finish; admission stays closed.
    Closed(&'static str),
    /// A seed step refused; see [`Stopped::is_closed`].
    Seed(Closed),
}

impl Stopped {
    /// Whether the operation is over. A lost seed session is not: the
    /// producer resumes from its own slots.
    pub fn is_closed(&self) -> bool {
        match self {
            Self::Retry(_) => false,
            Self::Closed(_) => true,
            Self::Seed(reason) => !matches!(
                reason,
                Closed::Database
                    | Closed::NotLeader
                    | Closed::Session
                    | Closed::CpUnavailable
                    | Closed::InjectedCrash
            ),
        }
    }
}

impl From<AllocatorError> for Stopped {
    fn from(error: AllocatorError) -> Self {
        match error {
            AllocatorError::Journal(code) if journal_unknown(code) => Self::Retry(code),
            // A lost rejoin session (`host_record_session_lost*`) is not
            // here: the node released its lock, so the run is refused
            // (decision 2026-12-18 (1)).
            AllocatorError::Record("host_record_busy" | "host_record_io") => {
                Self::Retry("host_record_unavailable")
            }
            // The node's own transient refusals of a replace (its
            // `HostError::Retry`, decision D1): the same command again.
            AllocatorError::Record(code @ ("writers_still_running" | "slot_change_busy")) => {
                Self::Retry(code)
            }
            AllocatorError::Journal(code)
            | AllocatorError::Record(code)
            | AllocatorError::Refused(code) => Self::Closed(code),
        }
    }
}

/// Journal errors that say nothing about the request: the connection (sqlx
/// Io, Tls, pool timeout or closed: `db_connection`), a
/// timeout, resources, a serialization conflict, a sampler session that
/// is closing. Every SQL refusal (`cas_refused`, `invalid_argument`,
/// `permission_denied`, a constraint, a highwater mismatch) and every
/// unreadable answer is deterministic: retrying it would only keep the old
/// source held.
fn journal_unknown(code: &str) -> bool {
    matches!(
        code,
        "db_connection"
            | "db_timeout"
            | "db_resources"
            | "db_conflict"
            | "budget_sampler_connected"
    )
}

impl From<PromoteError> for Stopped {
    fn from(error: PromoteError) -> Self {
        match error {
            PromoteError::Actor(code) => Self::Retry(code),
            PromoteError::Refused(code) => Self::Closed(code),
        }
    }
}

impl From<SeedRefused> for Stopped {
    fn from(refused: SeedRefused) -> Self {
        match refused {
            SeedRefused::OperationMismatch => Self::Closed("seed_operation_mismatch"),
            SeedRefused::Closed(reason) => Self::Seed(reason),
        }
    }
}

impl From<RecordError> for Stopped {
    fn from(error: RecordError) -> Self {
        AllocatorError::from(error).into()
    }
}

impl From<Closed> for Stopped {
    fn from(reason: Closed) -> Self {
        Self::Seed(reason)
    }
}

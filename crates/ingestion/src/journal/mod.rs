//! Transaction boundary: implementations own locks, lookups, commit and ACK.
//! A PostgreSQL implementation belongs to 2-01 S3, not this preparation.
mod context;
mod prepare;
mod types;
mod unavailable;
pub use context::{
    BudgetSnapshot, Coverage, DurabilityMode, IngestContext, Step6Witness, TariffVersion,
    TimezoneState, TimezoneSwitch, VisitorInput, VisitorSalt,
};
pub use prepare::PreparedEvent;
pub use types::{
    AuthorizedTenant, BusinessKey, Candidate, EnvKind, EventKey, EventOutcome, EventResult,
    KeyMatches, Persistence, RefusalCode, VersionedTag, WriteError, WriteInput, WriteOutput,
    WritePlan,
};
pub use unavailable::UnavailableReason;

#[cfg(any(test, feature = "test-hooks"))]
pub mod fake;

use std::future::Future;

/// The writer samples primary UTC once, before waiting for sorted key locks.
/// Under those locks it takes a fresh lookup snapshot and calls resolve_batch.
/// It atomically commits keys and records, then enforces the durability barrier
/// and the original body-completion ACK deadline. Unknown connections are
/// physically discarded; no implementation may send CancelRequest.
pub trait JournalWriter: Send + Sync {
    fn write(
        &self,
        input: WriteInput,
    ) -> impl Future<Output = Result<WriteOutput, WriteError>> + Send;
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests_binding;
#[cfg(test)]
mod tests_enrichment;
#[cfg(test)]
mod tests_faults;
#[cfg(test)]
mod tests_freshness;
#[cfg(test)]
mod tests_golden;
#[cfg(test)]
mod tests_review;
#[cfg(test)]
mod tests_windows;

//! Journal cleanup (2-01 S7; ADR-0001 §4а, §9).
//!
//! `journal_maint` drops an event hour or deletes rows only after the repeated
//! ancestry check and the cleanup bound. A pause blocks that destruction and
//! does not block a forward event partition. H is read, never written.
//! Resume, LOGIN failover and unpausing stay in 4-07 and 4-08.

mod cleaner;
mod detach_watch;
mod events;
mod limits;
mod sql;

pub use cleaner::{Cleaner, CleanupError};
pub use events::CleanupEvent;
pub use limits::{CleanupLimits, LimitsError};
#[cfg(feature = "test-hooks")]
pub use sql::Deleted;

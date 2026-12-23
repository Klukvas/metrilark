//! Backup manifests (ADR-0008 п. 10, 4-07 S7, D-8): the shell wrappers call
//! `metrilark backup manifest start|done`, so cursors are read with typed SQL
//! under the model's logins and sha256 is computed in one place.
pub mod ledger;
pub mod manifest;
pub mod plan;
mod write;

pub use write::{
    ArchiveWorker, DoneRequest, ManifestWriteError, ScheduledLedger, collect_scheduled_ledger,
    confirm_ledger_publication, read_cursors, supervision, write_done, write_scheduled_ledger,
    write_start,
};

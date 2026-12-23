//! What a recovery step holds for its whole life (review of the recovery
//! channel, item 1): this slot's `host.lock` and then the slot-change lock.
//! The opening steps (`open-ingest`, `open-api`, `start-salt-rotator`) and
//! the wipe take only the slot-change lock, so while a gap capture or a
//! probe runs they answer `slot_change_busy` instead of reopening a writer
//! under it; the closing re-read of `host.record` cannot see such a start.
//!
//! The same lock order as the rejoin session (`host.lock`, then the
//! slot-change lock), both taken without waiting: a busy lock is a retry,
//! never a wait, so no two steps can deadlock on them.

use std::io::ErrorKind;

use super::HostError;
use super::node::{Node, SlotChange};
use crate::restore::core::host_record::{RecordError, RecordLock, Slot};
use metrilark_ingestion::budget_sampler::seed::Closed;

pub struct RecoveryHold {
    record: RecordLock,
    _change: SlotChange,
}

impl std::fmt::Debug for RecoveryHold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecoveryHold").finish_non_exhaustive()
    }
}

impl RecoveryHold {
    /// Both locks now, or the reason why not: busy and I/O are retries
    /// (item 3), a lock that is not a plain file or is absent is refused.
    pub fn take(node: &Node) -> Result<Self, HostError> {
        let record = node.store().lock().map_err(lock_error)?;
        let change = node.changing_slot()?;
        Ok(Self {
            record,
            _change: change,
        })
    }

    /// The whole gate of a recovery step, in order: the node's own
    /// `node-environment` says `test`, the slot is this node's, then both
    /// locks. Nothing is locked on a node that is not a test node.
    pub fn gated(node: &Node, slot: Slot) -> Result<Self, HostError> {
        node.require_test_environment()?;
        node.own(slot)?;
        Self::take(node)
    }

    /// [`Self::gated`] for the CLI run on the node itself (review of the
    /// node program, item 2): the same gate as over ssh, its refusals the
    /// session's, a busy lock a conflict as before.
    pub fn local(node: &Node, slot: Slot) -> Result<Self, Closed> {
        node.require_test_environment()
            .map_err(|_| Closed::Session)?;
        node.own(slot).map_err(|_| Closed::Session)?;
        Self::take(node).map_err(|_| Closed::Conflict)
    }

    pub fn record(&self) -> &RecordLock {
        &self.record
    }
}

fn lock_error(error: RecordError) -> HostError {
    match error {
        RecordError::Busy => HostError::Retry("host_record_busy"),
        RecordError::Corrupt => HostError::Refused("host_lock_not_a_file"),
        // journal-init creates the lock as the slot's account; root never does.
        RecordError::Io(ErrorKind::NotFound) => HostError::Refused("host_lock_absent"),
        RecordError::Io(_) => HostError::Retry("host_record_io"),
    }
}

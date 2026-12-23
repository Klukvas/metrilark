//! The local promote actor of a failover over the candidate's node
//! ([`LocalActor`], ADR-0001 §4 step 4): the node's `cluster-status` and
//! `promote` steps (decision D8: status first, idempotent, 5 minutes) do
//! the work on the node, and the receipts stay with the operator, in
//! `promotions/<operation>.json` of its state directory, written once.
//!
//! Every step names the candidate's own slot, so a node reached at the
//! other's address refuses it. An answer that names another step, slot or
//! operation is no proof and closes the run.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::node::{NodeChannel, NodeError, NodeStep, completed};
use super::node_step::ClusterAnswer;
use crate::restore::core::host_record::Slot;
use crate::restore::core::promote_actor::{
    ClusterStatus, LocalActor, Pgdata, PromoteError, PromotionReceipt,
};

/// The receipts' directory under the operator's state directory.
pub const PROMOTIONS: &str = "promotions";

/// [`LocalActor`] on the node of one slot, for one operation.
#[derive(Debug)]
pub struct NodeActor<C> {
    channel: C,
    slot: Slot,
    operation: Uuid,
    receipts: PathBuf,
    /// Whether the node's control-pg was still a standby at the last status.
    control_plane_in_recovery: Option<bool>,
}

impl<C> NodeActor<C> {
    /// `state_dir` is the operator's state directory; `promotions/` is made
    /// there (0700) when missing.
    pub fn new(
        channel: C,
        slot: Slot,
        operation: Uuid,
        state_dir: &Path,
    ) -> Result<Self, PromoteError> {
        let receipts = state_dir.join(PROMOTIONS);
        create_private(&receipts)
            .map_err(|_| PromoteError::Actor("promotion_receipts_unusable"))?;
        Ok(Self {
            channel,
            slot,
            operation,
            receipts,
            control_plane_in_recovery: None,
        })
    }

    /// The control-pg's recovery state as the last `cluster-status` read it.
    pub fn control_plane_in_recovery(&self) -> Option<bool> {
        self.control_plane_in_recovery
    }

    pub fn channel_mut(&mut self) -> &mut C {
        &mut self.channel
    }

    fn own(&self, pgdata: Pgdata) -> Result<(), PromoteError> {
        if pgdata.slot() == self.slot {
            Ok(())
        } else {
            Err(PromoteError::Refused("actor_slot_mismatch"))
        }
    }

    fn path(&self, operation: Uuid) -> PathBuf {
        self.receipts.join(name(operation))
    }
}

fn name(operation: Uuid) -> String {
    format!("{}.json", operation.hyphenated())
}

/// A 0700 directory of this user, made when missing; an existing one must
/// already be exactly that.
pub(crate) fn create_private(directory: &Path) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
    match fs::DirBuilder::new().mode(0o700).create(directory) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let metadata = fs::symlink_metadata(directory)?;
            let private = metadata.is_dir()
                && metadata.mode() & 0o077 == 0
                && metadata.uid() == rustix::process::geteuid().as_raw();
            if private {
                Ok(())
            } else {
                Err(io::Error::from(io::ErrorKind::PermissionDenied))
            }
        }
        Err(error) => Err(error),
    }
}

/// A node error as the actor's: a refusal closes, the rest is retried.
fn actor_error(error: NodeError) -> PromoteError {
    match error {
        NodeError::Refused(code) => PromoteError::Refused(code),
        NodeError::Retry(code) | NodeError::Unreachable(code) => PromoteError::Actor(code),
    }
}

/// The receipt file, version 1.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    version: u8,
    operation: Uuid,
    assignment: Uuid,
    dataset: Uuid,
    parent_generation: i32,
    parent_activation: Uuid,
    slot: String,
    target_incarnation: Uuid,
    system_identifier: u64,
    parent_timeline: u32,
    child_timeline: u32,
    fork_lsn: String,
}

const VERSION: u8 = 1;
/// A receipt is a few hundred bytes; anything larger is not one.
const MAX_RECEIPT: u64 = 4096;

impl From<&PromotionReceipt> for Stored {
    fn from(receipt: &PromotionReceipt) -> Self {
        Self {
            version: VERSION,
            operation: receipt.operation,
            assignment: receipt.assignment,
            dataset: receipt.dataset,
            parent_generation: receipt.parent_generation,
            parent_activation: receipt.parent_activation,
            slot: receipt.slot.as_str().to_owned(),
            target_incarnation: receipt.target_incarnation,
            system_identifier: receipt.system_identifier,
            parent_timeline: receipt.parent_timeline,
            child_timeline: receipt.child_timeline,
            fork_lsn: receipt.fork_lsn.clone(),
        }
    }
}

impl Stored {
    fn into_receipt(self) -> Option<PromotionReceipt> {
        (self.version == VERSION).then_some(())?;
        Some(PromotionReceipt {
            operation: self.operation,
            assignment: self.assignment,
            dataset: self.dataset,
            parent_generation: self.parent_generation,
            parent_activation: self.parent_activation,
            slot: Slot::parse(&self.slot)?,
            target_incarnation: self.target_incarnation,
            system_identifier: self.system_identifier,
            parent_timeline: self.parent_timeline,
            child_timeline: self.child_timeline,
            fork_lsn: self.fork_lsn,
        })
    }
}

impl<C: NodeChannel + Send> LocalActor for NodeActor<C> {
    async fn status(&mut self, pgdata: Pgdata) -> Result<ClusterStatus, PromoteError> {
        self.own(pgdata)?;
        let step = NodeStep::ClusterStatus(self.slot);
        let answer = self
            .channel
            .run(self.slot, step, self.operation)
            .await
            .map_err(actor_error)?;
        let unreadable = PromoteError::Refused("cluster_status_unreadable");
        let status: ClusterAnswer = serde_json::from_str(&answer).map_err(|_| unreadable)?;
        if status.step != "cluster-status"
            || status.slot != self.slot.as_str()
            || status.operation != self.operation
        {
            return Err(unreadable);
        }
        self.control_plane_in_recovery = Some(status.control_plane_in_recovery);
        Ok(ClusterStatus {
            peer_service: status.peer_service,
            system_identifier: status.system_identifier,
            in_recovery: status.in_recovery,
            timeline: status.timeline,
            fork_lsn: status.fork_lsn,
        })
    }

    async fn promote(&mut self, pgdata: Pgdata) -> Result<(), PromoteError> {
        self.own(pgdata)?;
        let step = NodeStep::Promote(self.slot);
        let answer = self
            .channel
            .run(self.slot, step, self.operation)
            .await
            .map_err(actor_error)?;
        if completed(&answer, step, self.slot, self.operation) {
            Ok(())
        } else {
            Err(PromoteError::Refused("promote_answer_unreadable"))
        }
    }

    async fn receipt(&mut self, operation: Uuid) -> Result<Option<PromotionReceipt>, PromoteError> {
        read_receipt(&self.path(operation), operation)
    }

    async fn write_receipt(&mut self, receipt: &PromotionReceipt) -> Result<(), PromoteError> {
        let unwritable = PromoteError::Actor("promotion_receipt_unwritable");
        let bytes = serde_json::to_vec(&Stored::from(receipt)).map_err(|_| unwritable)?;
        match create_once(&self.receipts, &name(receipt.operation), &bytes) {
            Ok(()) => Ok(()),
            // Another writer won: only the same content is this receipt.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                match read_receipt(&self.path(receipt.operation), receipt.operation)? {
                    Some(stored) if stored == *receipt => Ok(()),
                    _ => Err(PromoteError::Refused("promotion_receipt_conflict")),
                }
            }
            Err(_) => Err(unwritable),
        }
    }
}

/// `name` in `directory` with `bytes`, durable, only if no file has that
/// name: a full temporary file is hard-linked to the final name, which
/// fails with `AlreadyExists` instead of replacing anything, so two writers
/// can never both believe they wrote it.
fn create_once(directory: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write as _;
    let temporary = directory.join(format!(".{name}.{}.tmp", Uuid::new_v4().simple()));
    let written = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::hard_link(&temporary, directory.join(name))
    })();
    let removed = fs::remove_file(&temporary);
    written?;
    removed?;
    fs::File::open(directory)?.sync_all()
}

fn read_receipt(path: &Path, operation: Uuid) -> Result<Option<PromotionReceipt>, PromoteError> {
    let corrupt = PromoteError::Refused("promotion_receipt_corrupt");
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(PromoteError::Actor("promotion_receipt_unreadable")),
    };
    if !metadata.is_file() || metadata.len() > MAX_RECEIPT {
        return Err(corrupt);
    }
    let bytes = fs::read(path).map_err(|_| PromoteError::Actor("promotion_receipt_unreadable"))?;
    let stored: Stored = serde_json::from_slice(&bytes).map_err(|_| corrupt)?;
    let receipt = stored.into_receipt().ok_or(corrupt)?;
    if receipt.operation != operation {
        return Err(corrupt);
    }
    Ok(Some(receipt))
}

#[cfg(test)]
#[path = "actor_tests.rs"]
mod tests;

//! Two pinned SSH sessions, opened in slot order. The same choice digest
//! and operation travel on both. Each turn commits to the previous reply,
//! including a fresh challenge from the locked node.
use super::{
    CLOSED, Deserialize, Digest, Hash, HostError, HostRecord, Record, Serialize, Sha256, Slot, Utc,
    Uuid,
};
use crate::{
    backup::manifest::{Store, valid_backup_id},
    fencing::{node::SshNodes, node_step::NodeStep},
    restore::{journal::live::Recheck, services::frame},
};
use std::time::Duration;
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt},
    time::timeout,
};

#[path = "selection_remote.rs"]
mod remote;
#[path = "selection_service.rs"]
mod service;
pub(crate) use remote::RemoteRead;
pub(crate) use remote::guard::{ReadbackPin, StepHold};
pub use remote::{confirm_remote, inspect_remote, retain_remote};
pub use service::serve_test_node;

type Result<T> = std::result::Result<T, HostError>;
const VERSION: u8 = 1;

fn hash(value: &impl Serialize) -> Result<Hash> {
    let mut sha = Sha256::new().chain_update(b"metrilark-choice-session-v1\0");
    serde_json::to_writer(&mut sha, value).map_err(|_| CLOSED)?;
    Ok(sha.finalize().into())
}

async fn send(out: &mut (impl AsyncWrite + Unpin), value: &impl Serialize) -> Result<()> {
    frame::write(out, value).await.map_err(|_| CLOSED)?;
    out.flush().await.map_err(|_| CLOSED)
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
enum Mode {
    Retain,
    Inspect,
    Guard(Hash),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Open {
    version: u8,
    environment: String,
    slot: String,
    installation: Uuid,
    operation: Uuid,
    session: Uuid,
    mode: Mode,
}

impl Open {
    fn check(&self, slot: Slot, installation: Uuid, id: Uuid) -> Result<()> {
        if self.version != VERSION
            || self.environment != "test"
            || self.slot != slot.as_str()
            || self.installation != installation
            || installation.is_nil()
            || self.operation != id
            || id.is_nil()
            || matches!(self.mode, Mode::Guard(key) if key == [0; 32])
            || self.session.is_nil()
        {
            return Err(CLOSED);
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Offer {
    request: Hash,
    nonce: Uuid,
    host: String,
    existing: Option<Hash>,
}

impl Offer {
    fn check(&self, open: &Open) -> Result<HostRecord> {
        let host = HostRecord::decode(self.host.as_bytes()).map_err(|_| CLOSED)?;
        if self.request != hash(open)?
            || self.nonce.is_nil()
            || host.encode() != self.host.as_bytes()
            || host.slot.as_str() != open.slot
            || self.existing == Some([0; 32])
            || (open.mode != Mode::Retain && self.existing.is_none())
        {
            return Err(CLOSED);
        }
        Ok(host)
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
enum Phase {
    Prepare,
    Empty,
    Reserve,
    Publish,
    Verify,
    Helper,
    BeforeCommit,
    Committed,
    Finish,
}

fn sequence(slot: Slot, new: bool, mode: Mode) -> &'static [Phase] {
    use Phase::{BeforeCommit, Committed, Empty, Finish, Prepare, Publish, Reserve, Verify};
    if matches!(mode, Mode::Guard(_)) {
        return &[Verify, BeforeCommit, Committed, Finish];
    }
    match (slot, new) {
        (Slot::A, true) => &[Prepare, Reserve, Publish, Verify, Verify, Verify, Finish],
        (Slot::B, true) => &[Prepare, Empty, Empty, Reserve, Publish, Verify, Finish],
        (_, false) => &[Verify, Finish],
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    previous: Hash,
    nonce: Uuid,
    digest: Hash,
    phase: Phase,
}

impl Grant {
    fn check(&self, previous: Hash, phase: Phase, expected: Option<Hash>) -> Result<()> {
        if self.previous != previous
            || self.nonce.is_nil()
            || self.phase != phase
            || self.digest == [0; 32]
            || expected.is_some_and(|d| d != self.digest)
        {
            return Err(CLOSED);
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    request: Hash,
    nonce: Uuid,
}

impl Reply {
    fn check(&self, grant: &Grant) -> Result<Hash> {
        if self.request != hash(grant)? || self.nonce.is_nil() {
            return Err(CLOSED);
        }
        hash(self)
    }
}

// A node only accepts first-generation paired records with a live copy.
// The operator must independently hold the catalog result and journal.
fn validate(record: &Record, host: &HostRecord, id: Uuid) -> Result<Hash> {
    let pin = &record.ledger;
    let point = &pin.point;
    let now = Utc::now();
    if record.version != 3
        || !record.matches(host, id)
        || point.store != Store::Ledger
        || !valid_backup_id(&point.backup_id)
        || pin.manifest_sha256 == [0; 32]
        || point.started_at > point.finished_at
        || point.finished_at > pin.at
        || pin.at > now
        || point
            .finished_at
            .checked_add_signed(Store::Ledger.lifetime())
            != Some(point.expires_at)
        || point.expires_at <= now
        || pin.from > pin.through
        || pin.through >= point.finished_at.date_naive()
    {
        return Err(CLOSED);
    }
    record.digest().map_err(|_| CLOSED)
}

#[cfg(test)]
#[path = "selection_wire_tests.rs"]
mod tests;

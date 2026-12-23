//! Independent step-2 evidence on the registered first-generation node.
//! No CP database, user path or serialized operator receipt participates.
//! A one-sided write is permanent evidence of an interrupted attempt.
use super::{
    Directory, HostError, Node, RecordLock, SESSION, Slot, Stored, bootstrap_record, refused,
};
use crate::{
    backup::{
        ledger::{LedgerCopy, LedgerPin, PlannedLedger},
        plan::Plan,
    },
    restore::{
        core::host_record::HostRecord,
        cp_restore::ledger::archive_load::{ArchivePlan, Projection},
    },
};
use chrono::{DateTime, Utc};
use metrilark_storage::{
    backup_store::{ManifestHistory, ManifestSink, VersionedSource},
    ledger_archive::S3LedgerArchive,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read, Write},
    sync::Arc,
};
use uuid::Uuid;

#[path = "selection_peer.rs"]
mod peer;
#[path = "selection_wire.rs"]
pub mod wire;
pub(super) use peer::StandbyLock;
pub use peer::{retain_pair, standby_pin};

const CHOICES: &str = "ledger-choices";
const PINS: &str = "ledger-choice-pins";
const CLOSED: HostError = HostError::Refused("ledger_choice_unconfirmed");
type Hash = [u8; 32];

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u8,
    operation: Uuid,
    dataset: Uuid,
    activation: Uuid,
    volume: Uuid,
    bootstrap: String,
    ledger: LedgerPin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    replica: Option<peer::Replica>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    installations: Option<[Uuid; 2]>,
}

impl Record {
    fn new(host: &HostRecord, operation: Uuid, ledger: LedgerPin) -> Self {
        Self {
            version: 1,
            operation,
            dataset: host.dataset,
            activation: host.activation,
            volume: host.volume_incarnation,
            bootstrap: host.receipt_sha256.clone(),
            ledger,
            replica: None,
            installations: None,
        }
    }
    fn installed(&self, slot: Slot) -> Option<Uuid> {
        self.installations
            .map(|ids| if slot == Slot::A { ids[0] } else { ids[1] })
    }

    fn bytes(&self) -> io::Result<Vec<u8>> {
        let bytes = serde_json::to_vec(self)?;
        if bytes.len() > 4096 {
            return Err(refused());
        }
        Ok(bytes)
    }
    fn digest(&self) -> io::Result<Hash> {
        Ok(Sha256::new()
            .chain_update(b"metrilark-ledger-choice-v1\0")
            .chain_update(self.bytes()?)
            .finalize()
            .into())
    }
}

fn bytes(dir: &Directory, name: &str) -> io::Result<Vec<u8>> {
    let mut result = Vec::new();
    dir.read(name)?.take(4097).read_to_end(&mut result)?;
    if result.len() > 4096 {
        return Err(refused());
    }
    Ok(result)
}

// A separate, pre-provisioned file. Never infer installation identity
// from a peer challenge, a volume or the retained choice itself.
fn installation(state: &File, owner: u32) -> io::Result<Option<Uuid>> {
    let Some(dir) = Directory::private(state, owner, "ledger-registration", false)? else {
        return Ok(None);
    };
    let data = bytes(&dir, "manifest.json")?;
    let id: Uuid = serde_json::from_slice(&data)?;
    if id.is_nil() || serde_json::to_vec(&id)? != data {
        return Err(refused());
    }
    Ok(Some(id))
}

fn read(state: &File, owner: u32, host: &HostRecord, id: Uuid) -> io::Result<Option<Record>> {
    let name = id.to_string();
    let value = |space| -> io::Result<Option<Vec<u8>>> {
        let Some(dir) = Directory::private(state, owner, space, false)? else {
            return Ok(None);
        };
        if !dir.present(&name)? {
            return Ok(None);
        }
        let data = bytes(&dir, &name)?;
        dir.sync()?;
        Ok(Some(data))
    };
    let (body, pin) = match (value(CHOICES)?, value(PINS)?) {
        (None, None) => return Ok(None),
        (Some(body), Some(pin)) => (body, pin),
        _ => return Err(refused()),
    };
    let record: Record = serde_json::from_slice(&body)?;
    if record.bytes()? != body
        || record.digest()?.as_slice() != pin
        || !record.matches(host, id)
        || record.installed(host.slot) != installation(state, owner)?
    {
        return Err(refused());
    }
    Ok(Some(record))
}

pub(super) fn binding(
    state: &File,
    owner: u32,
    lock: &RecordLock,
    header: &super::Header,
) -> Result<Option<Hash>, HostError> {
    let host = lock.read().map_err(|_| CLOSED)?.ok_or(CLOSED)?;
    let record = read(state, owner, &host, header.operation).map_err(|_| CLOSED)?;
    if let Some(peer) = record.as_ref().and_then(|r| r.replica.as_ref())
        && !peer.matches_header(header)
    {
        return Err(CLOSED);
    }
    record.map(|r| r.digest()).transpose().map_err(|_| CLOSED)
}

fn access(
    node: &Node,
    id: Uuid,
    action: impl FnOnce(&File, u32, &HostRecord) -> io::Result<Record>,
) -> Result<Record, HostError> {
    node.own(Slot::A)?;
    if id.is_nil() {
        return Err(CLOSED);
    }
    let change = node.changing_slot()?;
    if node.marker(SESSION)?.is_some() {
        return Err(CLOSED);
    }
    let lock = node.store().lock().map_err(|_| CLOSED)?;
    let host = lock.read().map_err(|_| CLOSED)?.ok_or(CLOSED)?;
    if !bootstrap_record(&host, host.volume_incarnation) {
        return Err(CLOSED);
    }
    let record = action(change.directory(), node.state_owner(), &host).map_err(|_| CLOSED)?;
    if lock.read().map_err(|_| CLOSED)?.as_ref() != Some(&host) {
        return Err(CLOSED);
    }
    Ok(record)
}

// Hold both directories until the pin and its exact document have
// reached disk. The remote service requests a fresh grant for each file.
struct Pending {
    name: String,
    values: Directory,
    pins: Directory,
    body: Vec<u8>,
    pin: Hash,
}
impl Pending {
    fn new(state: &File, owner: u32, record: &Record) -> io::Result<Self> {
        let name = record.operation.to_string();
        if Directory::claimed(state, owner, &name)? {
            return Err(refused());
        }
        let body = record.bytes()?;
        let pin = record.digest()?;
        let location = |space| Directory::private(state, owner, space, true)?.ok_or_else(refused);
        let values = location(CHOICES)?;
        let pins = location(PINS)?;
        let pending = (body.len() + pin.len()) as u64;
        values.small_object_space(pending)?;
        pins.small_object_space(pending)?;

        Ok(Self {
            name,
            values,
            pins,
            body,
            pin,
        })
    }
    fn save(&self, dir: &Directory, data: &[u8]) -> io::Result<()> {
        let mut file = dir.create(&self.name)?;
        file.write_all(data)?;
        file.sync_all()?;
        dir.sync()
    }
    fn reserve(&self) -> io::Result<()> {
        self.save(&self.pins, &self.pin)
    }
    fn publish(self) -> io::Result<()> {
        if bytes(&self.pins, &self.name)? != self.pin {
            return Err(refused());
        }
        self.save(&self.values, &self.body)
    }
}

fn publish(state: &File, owner: u32, host: &HostRecord, record: Record) -> io::Result<Record> {
    publish_checked(state, owner, host, record, &mut || Ok(()))
}

fn publish_checked(
    state: &File,
    owner: u32,
    host: &HostRecord,
    record: Record,
    confirm: &mut impl FnMut() -> io::Result<()>,
) -> io::Result<Record> {
    let id = record.operation;
    if let Some(old) = read(state, owner, host, id)? {
        return if old == record {
            Ok(old)
        } else {
            Err(refused())
        };
    }
    if record.installed(host.slot) != installation(state, owner)? {
        return Err(refused());
    }
    let pending = Pending::new(state, owner, &record)?;
    confirm()?;
    pending.reserve()?;
    confirm()?;
    pending.publish()?;
    if read(state, owner, host, id)?.as_ref() != Some(&record) {
        return Err(refused());
    }
    Ok(record)
}

/// Only a catalog selection with all recorded versions checked can be
/// published. The original slot and operation must precede cut capture.
pub fn retain(node: &Node, id: Uuid, chosen: &PlannedLedger) -> Result<(), HostError> {
    access(node, id, |state, uid, host| {
        let copy = chosen.copy();
        if !copy.matches_origin(host.dataset, host.activation, 1)
            || copy.pin().point.expires_at <= Utc::now()
        {
            return Err(refused());
        }
        publish(state, uid, host, Record::new(host, id, copy.pin().clone()))
    })
    .map(drop)
}

#[derive(Debug)]
struct Checked {
    node: Node,
    standby: Option<Node>,
    operation: Uuid,
    binding: Hash,
    installations: Option<[Uuid; 2]>,
    copy: LedgerCopy,
    projection: Projection,
}

/// Fresh read from fixed keys and version ids. There is intentionally no
/// constructor from a plan, receipt or command-line digest.
#[derive(Clone, Debug)]
pub struct Retained(Arc<Checked>);

impl Retained {
    pub(crate) fn registered(&self) -> bool {
        self.0.installations.is_some()
    }

    pub fn copy(&self) -> &LedgerCopy {
        &self.0.copy
    }
    /// Materialize only the selected suffix from its fixed daily keys.
    /// The live gate independently checks the actual worker seal.
    pub async fn load_plan(
        &self,
        archive: &S3LedgerArchive,
        sealed: DateTime<Utc>,
    ) -> Result<Option<ArchivePlan>, HostError> {
        self.confirm(self.0.operation)?;
        let plan = self
            .0
            .projection
            .plan(archive, self.copy(), sealed)
            .await
            .map_err(|_| CLOSED)?;
        self.confirm(self.0.operation)?;
        Ok(plan)
    }

    pub(crate) async fn replay_suffix(
        &self,
        archive: &S3LedgerArchive,
        count: usize,
    ) -> Result<Option<ArchivePlan>, HostError> {
        self.confirm(self.0.operation)?;
        let plan = self
            .0
            .projection
            .suffix(archive, self.copy(), count)
            .await
            .map_err(|_| CLOSED)?;
        self.confirm(self.0.operation)?;
        Ok(plan)
    }

    pub(crate) fn confirm(&self, id: Uuid) -> Result<Hash, HostError> {
        let pin = self.binding(id)?;
        let current = peer::original(&self.0.node, self.0.standby.as_ref(), id)?;
        if current.digest().map_err(|_| CLOSED)? != pin {
            return Err(CLOSED);
        }
        Ok(pin)
    }
    pub(crate) fn binding(&self, id: Uuid) -> Result<Hash, HostError> {
        if self.0.operation != id || self.copy().pin().point.expires_at <= Utc::now() {
            return Err(CLOSED);
        }
        Ok(self.0.binding)
    }
}

pub async fn reopen(
    node: &Node,
    id: Uuid,
    evidence: &(impl ManifestHistory + ManifestSink),
    versions: &dyn VersionedSource,
    archive: &S3LedgerArchive,
) -> Result<Retained, HostError> {
    Box::pin(reopen_inner(node, None, id, evidence, versions, archive)).await
}

/// Reopen the original choice only when both registrations and every
/// byte of both retained records still agree.
pub async fn reopen_pair(
    node: &Node,
    standby: &Node,
    id: Uuid,
    evidence: &(impl ManifestHistory + ManifestSink),
    versions: &dyn VersionedSource,
    archive: &S3LedgerArchive,
) -> Result<Retained, HostError> {
    Box::pin(reopen_inner(
        node,
        Some(standby),
        id,
        evidence,
        versions,
        archive,
    ))
    .await
}

async fn reopen_inner(
    node: &Node,
    standby: Option<&Node>,
    id: Uuid,
    evidence: &(impl ManifestHistory + ManifestSink),
    versions: &dyn VersionedSource,
    archive: &S3LedgerArchive,
) -> Result<Retained, HostError> {
    let original = || peer::original(node, standby, id);
    let record = original()?;
    let (copy, projection) = Box::pin(verified_copy(&record, evidence, versions, archive)).await?;
    if original()? != record {
        return Err(CLOSED);
    }
    Ok(Retained(Arc::new(Checked {
        node: node.clone(),
        standby: standby.cloned(),
        operation: id,
        binding: record.digest().map_err(|_| CLOSED)?,
        installations: record.installations,
        copy,
        projection,
    })))
}

async fn verified_copy(
    record: &Record,
    evidence: &(impl ManifestHistory + ManifestSink),
    versions: &dyn VersionedSource,
    archive: &S3LedgerArchive,
) -> Result<(LedgerCopy, Projection), HostError> {
    let plan = Plan {
        at: record.ledger.at,
        pg: None,
        ch: None,
        ledger: Some(record.ledger.point.clone()),
    };
    // Release both locks for object I/O. Never list or reselect on restart.
    let load = async || {
        LedgerCopy::read(evidence, &plan, Utc::now())
            .await
            .map_err(|_| CLOSED)
    };
    let copy = load().await?;
    if copy.pin() != &record.ledger || !copy.matches_origin(record.dataset, record.activation, 1) {
        return Err(CLOSED);
    }
    copy.verify_versions(versions).await.map_err(|_| CLOSED)?;
    let projection = Box::pin(Projection::read(archive, &copy))
        .await
        .map_err(|_| CLOSED)?;
    if load().await?.pin() != copy.pin() {
        return Err(CLOSED);
    }
    Ok((copy, projection))
}

impl<'a> Stored<'a> {
    pub fn with_ledger(mut self, selection: &Retained) -> Result<Self, HostError> {
        if Some(selection.binding(self.proof.header.operation)?) != self.choice {
            return Err(CLOSED);
        }
        self.verified = Some(selection.clone());
        Ok(self)
    }

    pub(crate) fn registered_ledger(&self) -> Option<&Retained> {
        self.verified.as_ref().filter(|v| v.registered())
    }

    pub(super) fn standby(&self) -> Option<Node> {
        self.verified.as_ref()?.0.standby.clone()
    }

    pub(crate) fn ledger_binding(&self) -> Result<Option<Hash>, HostError> {
        let pin = self
            .verified
            .as_ref()
            .map(|r| r.binding(self.proof.header.operation))
            .transpose()?;
        if pin != self.choice {
            return Err(CLOSED);
        }
        Ok(pin)
    }

    /// Called only after releasing the cut lock and completing a node call.
    pub(crate) fn confirm_choice(&self) -> Result<(), HostError> {
        let pin = self
            .verified
            .as_ref()
            .map(|r| r.confirm(self.proof.header.operation))
            .transpose()?;
        if pin != self.choice {
            return Err(CLOSED);
        }
        Ok(())
    }

    pub(crate) fn check_plan(
        &self,
        sealed: DateTime<Utc>,
        plan: Option<&ArchivePlan>,
        witness: &crate::restore::journal::live::Witness,
    ) -> Result<Option<Hash>, HostError> {
        let pin = self.ledger_binding()?;
        // A fresh standalone cut on a replacement volume cannot vouch
        // for an archive after both primary choice files disappeared.
        if witness.candidate.is_some() && plan.is_some() && pin.is_none() {
            return Err(CLOSED);
        }
        if let Some(selected) = self.verified.as_ref()
            && (selected.0.standby.is_some() != witness.candidate.is_some()
                || !selected.0.projection.matches(sealed, plan))
        {
            return Err(CLOSED);
        }
        Ok(pin)
    }
}

#[cfg(test)]
#[path = "selection_tests.rs"]
mod tests;

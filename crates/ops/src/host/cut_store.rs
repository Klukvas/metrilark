//! Durable first-generation proof on the registered node. No caller path
//! is accepted. A body and its independent receipt become visible together.
//! This module does not acquire the database cut or authenticate a caller.
mod directory;
pub mod selection;

use super::{HostError, Node, node::SESSION, recovery::bootstrap_record};
use crate::restore::core::rebase::AncestryReceipt;
use crate::restore::core::{
    cut_file::{self, Header, Manifest, Readback},
    host_record::{RecordLock, Slot},
};
use directory::Directory;
use metrilark_ingestion::budget_sampler::seed::Cursor;
use metrilark_ingestion::journal_readback::derived_uuid;
use metrilark_ingestion::journal_readback::hex;
use sha2::{Digest, Sha256};
use std::io::{self, Read, Write};
use uuid::Uuid;

const BODY: &str = "body.ndjson";
const RECEIPT: &str = "manifest.json";
const CLOSED: HostError = HostError::Refused("coverage_unconfirmed");

fn refused() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "unconfirmed coverage")
}

fn check_record(lock: &RecordLock, header: &Header) -> Result<(), HostError> {
    let r = lock.read().map_err(|_| CLOSED)?.ok_or(CLOSED)?;
    if !bootstrap_record(&r, header.volume)
        || r.dataset != header.dataset
        || r.activation != header.activation
        || r.receipt_sha256 != hex(&header.bootstrap_sha256)
    {
        return Err(CLOSED);
    }
    Ok(())
}

#[derive(Debug)]
pub struct Stored<'a> {
    node: Node,
    choice: Option<[u8; 32]>,
    verified: Option<selection::Retained>,
    proof: Readback<'a>,
}

pub(crate) struct Hold {
    change: super::node::SlotChange,
    owner: u32,
    choice: Option<[u8; 32]>,
    record: RecordLock,
    standby: Option<selection::StandbyLock>,
}

impl Hold {
    pub fn check(&self, header: &Header) -> Result<(), HostError> {
        check_record(&self.record, header)?;
        if selection::binding(self.change.directory(), self.owner, &self.record, header)?
            != self.choice
        {
            return Err(CLOSED);
        }
        if let Some(standby) = &self.standby {
            standby.check(header.operation, self.choice.ok_or(CLOSED)?)?;
        }
        Ok(())
    }
}

impl<'a> Stored<'a> {
    /// Do not hold a host lock during the two quiet probes. After their
    /// replies, reopen the full immutable pair on the original node and
    /// retain both locks until the control-plane transaction has ended.
    async fn relock(&self) -> Result<Hold, HostError> {
        let header = self.proof.header.clone();
        let expected = self.proof.manifest;
        let node = self.node.clone();
        let standby = self.standby();
        let locks = tokio::task::spawn_blocking(move || {
            let (_, mut locks) = checked(&node, &header, expected, None::<io::Empty>)?;
            if let Some(standby) = standby {
                locks.standby = Some(selection::StandbyLock::take(&standby)?);
                locks.check(&header)?;
            }
            Ok::<_, HostError>(locks)
        })
        .await
        .map_err(|_| CLOSED)??;
        if self.choice != locks.choice {
            return Err(CLOSED);
        }
        Ok(locks)
    }
    pub(crate) fn proof(&self) -> &Readback<'a> {
        &self.proof
    }

    pub fn manifest(&self) -> Manifest {
        self.proof.manifest
    }

    /// Only for an unchanged first-generation ledger. Source and target
    /// are identical. The immutable file includes the bootstrap ancestry.
    /// Record this receipt in the original CAS, before checking steps 7–8.
    pub fn ledger_receipt(&self, cursor: Cursor) -> Result<AncestryReceipt, HostError> {
        cursor.validate().map_err(|_| CLOSED)?;
        let h = self.proof.header;
        if cursor.origin.dataset_id != h.dataset
            || cursor.origin.activation_id != h.activation
            || cursor.origin.epoch != 1
            || cursor.position.is_none_or(|p| p.txid > i64::MAX as u64)
        {
            return Err(CLOSED);
        }
        let payload = serde_json::to_vec(&(
            "metrilark-unchanged-ledger-v1",
            h.operation,
            h.coverage,
            self.proof.manifest,
            h.bootstrap_sha256,
            cursor,
            cursor,
        ))
        .map_err(|_| CLOSED)?;
        let sha256: [u8; 32] = match self.choice {
            None => Sha256::digest(&payload).into(),
            Some(choice) => Sha256::new()
                .chain_update(b"metrilark-unchanged-ledger-v2\0")
                .chain_update(choice)
                .chain_update(&payload)
                .finalize()
                .into(),
        };
        let id = derived_uuid("unchanged-ledger-receipt-v1", &[&hex(&sha256)]);
        Ok(AncestryReceipt { id, sha256 })
    }
}

/// Read from the registered directory only. Absence, including a partial
/// publication, never authorizes the creation of a new source.
pub fn reopen<'a>(
    node: &Node,
    header: &'a Header,
    expected: Manifest,
) -> Result<Stored<'a>, HostError> {
    checked(node, header, expected, None::<io::Empty>).map(|(stored, _)| stored)
}

/// The incoming stream must end at the last LF. Exact retries read the
/// existing object and compare the submitted stream without rewriting.
pub fn publish<'a>(
    node: &Node,
    header: &'a Header,
    expected: Manifest,
    input: impl Read,
) -> Result<Stored<'a>, HostError> {
    checked(node, header, expected, Some(input)).map(|(stored, _)| stored)
}

fn checked<'a>(
    node: &Node,
    header: &'a Header,
    expected: Manifest,
    input: Option<impl Read>,
) -> Result<(Stored<'a>, Hold), HostError> {
    node.own(Slot::A)?;
    if header.operation.is_nil() {
        return Err(CLOSED);
    }
    let change = node.changing_slot()?;
    if node.marker(SESSION)?.is_some() {
        return Err(CLOSED);
    }
    let lock = node
        .store()
        .lock()
        .map_err(|_| HostError::Retry("coverage_record_busy"))?;
    check_record(&lock, header)?;
    let (dir, pins) = Directory::store(change.directory(), node.state_owner(), input.is_some())
        .map_err(|_| CLOSED)?;
    let choice = selection::binding(change.directory(), node.state_owner(), &lock, header)?;
    let result = access(&dir, &pins, header, expected, choice, input).map_err(|_| CLOSED)?;
    let hold = Hold {
        change,
        owner: node.state_owner(),
        choice,
        record: lock,
        standby: None,
    };
    hold.check(header)?;
    Ok((
        Stored {
            node: node.clone(),
            choice,
            verified: None,
            proof: result,
        },
        hold,
    ))
}

fn receipt(header: &Header, expected: Manifest, choice: Option<[u8; 32]>) -> io::Result<Vec<u8>> {
    let mut fields = serde_json::json!({
        "version":2,"operation_id":header.operation,"coverage_id":header.coverage,
        "flush_lsn":header.flush_lsn,"file":expected
    });
    if let Some(choice) = choice {
        fields["version"] = serde_json::json!(3);
        fields["ledger_choice"] = serde_json::json!(choice);
    }
    let mut bytes = serde_json::to_vec(&fields)?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// A hint, never a proof. These are the only two fields a new process
/// cannot independently reproduce from the original live source. Discard
/// the claimed manifest. Reopen must verify both receipts byte for byte
/// against the newly measured manifest and authenticate the full body.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Pin {
    version: u8,
    #[serde(default)]
    ledger_choice: Option<[u8; 32]>,
    operation_id: Uuid,
    coverage_id: Uuid,
    flush_lsn: u64,
    #[serde(rename = "file")]
    _file: serde::de::IgnoredAny,
}

pub(crate) fn hint(node: &Node, operation: Uuid) -> Result<(Uuid, u64), HostError> {
    node.own(Slot::A)?;
    if operation.is_nil() {
        return Err(CLOSED);
    }
    let change = node.changing_slot()?;
    if node.marker(SESSION)?.is_some() {
        return Err(CLOSED);
    }
    let (dir, pins) =
        Directory::store(change.directory(), node.state_owner(), false).map_err(|_| CLOSED)?;
    let name = operation.to_string();
    let op = dir.find(&name).map_err(|_| CLOSED)?.ok_or(CLOSED)?;
    let read = |file: std::fs::File| {
        let mut bytes = Vec::new();
        file.take(4097)
            .read_to_end(&mut bytes)
            .map_err(|_| CLOSED)?;
        if bytes.len() > 4096 {
            return Err(CLOSED);
        }
        Ok(bytes)
    };
    let bytes = read(pins.read(&name).map_err(|_| CLOSED)?)?;
    if bytes != read(op.read(RECEIPT).map_err(|_| CLOSED)?)? {
        return Err(CLOSED);
    }
    let pin: Pin = serde_json::from_slice(&bytes).map_err(|_| CLOSED)?;
    if !matches!((pin.version, pin.ledger_choice), (2, None) | (3, Some(_)))
        || pin.operation_id != operation
        || pin.coverage_id.is_nil()
        || pin.flush_lsn == 0
    {
        return Err(CLOSED);
    }
    Ok((pin.coverage_id, pin.flush_lsn))
}

fn access<'a>(
    dir: &Directory,
    pins: &Directory,
    header: &'a Header,
    expected: Manifest,
    choice: Option<[u8; 32]>,
    input: Option<impl Read>,
) -> io::Result<Readback<'a>> {
    let name = header.operation.to_string();
    let receipt = receipt(header, expected, choice)?;
    if let Some(input) = input {
        if dir.find(&name)?.is_some() {
            cut_file::verify(input, header, expected)?;
        } else {
            dir.space(pins, expected.bytes() + 2 * receipt.len() as u64)?;
            dir.install(&name, |stage| {
                let mut file = stage.create(BODY)?;
                let count = io::copy(&mut input.take(expected.bytes() + 1), &mut file)?;
                if count != expected.bytes() {
                    return Err(refused());
                }
                file.sync_all()?;
                drop(file);
                cut_file::verify(stage.read(BODY)?, header, expected)?;
                let mut proof = stage.create(RECEIPT)?;
                proof.write_all(&receipt)?;
                proof.sync_all()?;
                // This independent create-once pin outlives removal of
                // the entire object. A crash here requires reconciliation,
                // never reuse of an already claimed operation ID.
                let mut pin = pins.create(&name)?;
                pin.write_all(&receipt)?;
                pin.sync_all()?;
                pins.sync()?;
                Ok(())
            })?;
        }
    }
    // A previous process may have failed after the rename but before the
    // final directory sync. Repair durability before confirming a retry.
    dir.sync()?;
    dir.space(pins, 0)?;
    let op = dir.find(&name)?.ok_or_else(refused)?;
    for file in [pins.read(&name)?, op.read(RECEIPT)?] {
        let mut saved = Vec::new();
        file.take(4097).read_to_end(&mut saved)?;
        if saved != receipt {
            return Err(refused());
        }
    }
    cut_file::verify(op.read(BODY)?, header, expected)
}

#[cfg(test)]
mod tests;

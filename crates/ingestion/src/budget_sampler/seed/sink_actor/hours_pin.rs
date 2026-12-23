//! Private inventory for the first-generation verification pair. The
//! producer cannot supply a path or select this slot. A replay requires
//! the original digest in the independently committed reservation.
use super::{
    AtFlags, Closed, File, MAX_STORE_BYTES, Origin, SeedStore, Uuid, create, failure, fs,
    io_closed, read_file,
};
use crate::budget_sampler::seed::{ArtifactKind, Operation, sink_actor::gap::ReceiptRef};
use sha2::{Digest, Sha256};

const BODY: &str = "hours_inventory.body";
const TEMP: &str = ".hours_inventory.tmp";
const RESERVE: &str = "hours_inventory.reserve";
const LIMIT: u64 = 32 * 1024;

fn binding(
    op: Uuid,
    target: Origin,
    source: ReceiptRef,
    pin: [u8; 32],
) -> Result<[u8; 32], Closed> {
    let mut hash = Sha256::new().chain_update(b"metrilark-hours-slot-v1\0");
    serde_json::to_writer(&mut hash, &(op, target, source, pin)).map_err(|_| Closed::Envelope)?;
    Ok(hash.finalize().into())
}

fn read(dir: &File, expected: [u8; 32], pin: [u8; 32]) -> Result<Vec<u8>, Closed> {
    if read_file(dir, TEMP, LIMIT)?.is_some()
        || read_file(dir, RESERVE, 32)?.as_deref() != Some(expected.as_slice())
    {
        return Err(Closed::Partial);
    }
    let bytes = read_file(dir, BODY, LIMIT)?.ok_or(Closed::Partial)?;
    if SeedStore::hours_manifest_pin(&bytes)? != pin {
        return Err(Closed::Conflict);
    }
    dir.sync_all().map_err(|e| io_closed(&e))?;
    Ok(bytes)
}

impl SeedStore {
    pub fn hours_manifest_pin(bytes: &[u8]) -> Result<[u8; 32], Closed> {
        if bytes.is_empty() || bytes.len() as u64 > LIMIT {
            return Err(Closed::Cap);
        }
        Ok(Sha256::new()
            .chain_update(b"metrilark-hours-manifest-v1\0")
            .chain_update(bytes)
            .finalize()
            .into())
    }

    fn hours_directory(&self, op: &Operation, exposure: ReceiptRef) -> Result<File, Closed> {
        self.check_source_intent(op, exposure.id)?;
        let held = self.read_prearchive(op.operation_id, op.target, exposure)?;
        if held.operation != *op
            || held.live_window.is_none()
            || held.live_window != op.live_window_reference(op.source.frozen_cut)?
        {
            return Err(Closed::Conflict);
        }
        self.window_directory(op.operation_id, op.target, false)?
            .ok_or(Closed::Partial)
    }

    /// One attempt only. Never repair a missing manifest from a later
    /// read or from a verification pair that has already been published.
    pub fn reserve_hours_manifest(
        &self,
        op: &Operation,
        exposure: ReceiptRef,
        bytes: &[u8],
    ) -> Result<(), Closed> {
        let dir = self.hours_directory(op, exposure)?;
        if self
            .find(
                op.target.dataset_id,
                op.operation_id,
                ArtifactKind::SeedVerification,
            )?
            .is_some()
        {
            return Err(Closed::Conflict);
        }
        let pin = Self::hours_manifest_pin(bytes)?;
        let expected = binding(op.operation_id, op.target, exposure, pin)?;
        self.publish_hours(&dir, bytes, expected, pin)
    }

    fn publish_hours(
        &self,
        dir: &File,
        bytes: &[u8],
        expected: [u8; 32],
        pin: [u8; 32],
    ) -> Result<(), Closed> {
        if read_file(dir, BODY, LIMIT)?.is_some() || read_file(dir, TEMP, LIMIT)?.is_some() {
            return Err(Closed::Conflict);
        }
        let size = bytes.len() as u64;
        if size > LIMIT || self.used()?.saturating_add(size) > MAX_STORE_BYTES {
            return Err(Closed::Cap);
        }
        self.free_ok(size + 32)?;
        create(dir, RESERVE, &expected)?;
        dir.sync_all().map_err(|e| io_closed(&e))?;
        create(dir, TEMP, bytes)?;
        self.free_ok(0)?;
        fs::linkat(dir, TEMP, dir, BODY, AtFlags::empty()).map_err(failure)?;
        fs::unlinkat(dir, TEMP, AtFlags::empty()).map_err(failure)?;
        dir.sync_all().map_err(|e| io_closed(&e))?;
        if read(dir, expected, pin)? != bytes {
            return Err(Closed::Conflict);
        }
        Ok(())
    }

    pub fn read_hours_manifest(
        &self,
        op: &Operation,
        exposure: ReceiptRef,
        pin: [u8; 32],
    ) -> Result<Vec<u8>, Closed> {
        let dir = self.hours_directory(op, exposure)?;
        read(
            &dir,
            binding(op.operation_id, op.target, exposure, pin)?,
            pin,
        )
    }
}

#[cfg(test)]
#[path = "hours_pin_tests.rs"]
mod tests;

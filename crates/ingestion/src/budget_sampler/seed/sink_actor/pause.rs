//! Step 9. Pin the supervisor-approved pause before reserving either input.
//! This actor-only commitment is independent of the later prearchive proof.
use super::{
    AtFlags, Closed, Errno, File, MAX_STORE_BYTES, SeedStore, Uuid, create, failure, fs, io_closed,
    read_file,
};
use crate::budget_sampler::seed::Operation;
use sha2::{Digest as _, Sha256};

const BODY: &str = "source_intent.body";
const TEMP: &str = ".source_intent.tmp";
const SIZE: u64 = 32;

fn commitment(op: &Operation, exposure_id: Uuid) -> Result<[u8; 32], Closed> {
    op.validate()?;
    if exposure_id.is_nil() {
        return Err(Closed::Provenance);
    }
    let bytes = serde_json::to_vec(op).map_err(|_| Closed::Envelope)?;
    Ok(Sha256::new()
        .chain_update(b"metrilark-source-intent-v1\0")
        .chain_update(exposure_id.as_bytes())
        .chain_update(bytes)
        .finalize()
        .into())
}

// A body alone, an interrupted receipt publication, even a dangling symlink
// is evidence of prior use. Never follow or read an old payload here.
fn unused(dir: &File) -> Result<(), Closed> {
    for name in [
        "seed_source.reserve",
        ".seed_source.tmp",
        "seed_source.body",
        ".seed_source.receipt.tmp",
        "seed_source.receipt",
        "seed_overlap.reserve",
        ".seed_overlap.tmp",
        "seed_overlap.body",
        ".seed_overlap.receipt.tmp",
        "seed_overlap.receipt",
        "prearchive.reserve",
        ".prearchive.tmp",
        "prearchive.body",
    ] {
        match fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
            Err(Errno::NOENT) => {}
            Err(e) => return Err(failure(e)),
            Ok(_) => return Err(Closed::Conflict),
        }
    }
    Ok(())
}

fn matches_pin(dir: &File, expected: &[u8; 32]) -> Result<bool, Closed> {
    if read_file(dir, TEMP, SIZE)?.is_some() {
        return Err(Closed::Partial);
    }
    match read_file(dir, BODY, SIZE)? {
        None => Ok(false),
        Some(bytes) if bytes.len() != expected.len() => Err(Closed::Partial),
        Some(bytes) if bytes.as_slice() == expected => Ok(true),
        Some(_) => Err(Closed::Conflict),
    }
}

impl SeedStore {
    /// Call after ACK and before starting a source capture. The first
    /// commitment survives a lost reply, even before a journal is opened.
    pub fn pin_source_intent(&self, op: &Operation, exposure_id: Uuid) -> Result<(), Closed> {
        let expected = commitment(op, exposure_id)?;
        let dir = self
            .window_directory(op.operation_id, op.target, true)?
            .ok_or(Closed::Partial)?;
        if !matches_pin(&dir, &expected)? {
            unused(&dir)?;
            if self.used()?.saturating_add(SIZE) > MAX_STORE_BYTES {
                return Err(Closed::Cap);
            }
            self.free_ok(SIZE)?;
            create(&dir, TEMP, &expected)?;
            dir.sync_all().map_err(|e| io_closed(&e))?;
            // Refuse a legacy reservation observed while claiming the slot.
            unused(&dir)?;
            fs::linkat(&dir, TEMP, &dir, BODY, AtFlags::empty()).map_err(failure)?;
            // A pre-existing slot racing the link leaves both names, which
            // read_file rejects even if only one caller observes the failure.
            unused(&dir)?;
            fs::unlinkat(&dir, TEMP, AtFlags::empty()).map_err(failure)?;
        }
        // A concurrent retry may have seen the link before the first sync.
        dir.sync_all().map_err(|e| io_closed(&e))?;
        self.check_source_intent(op, exposure_id)
    }

    /// Replay and gap capture must only consume a previously approved intent.
    pub fn check_source_intent(&self, op: &Operation, exposure_id: Uuid) -> Result<(), Closed> {
        let expected = commitment(op, exposure_id)?;
        let dir = self
            .window_directory(op.operation_id, op.target, false)?
            .ok_or(Closed::Partial)?;
        if !matches_pin(&dir, &expected)? {
            return Err(Closed::Partial);
        }
        Ok(())
    }
}

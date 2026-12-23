//! Actor-private R6 status. The reservation commits to the first approved
//! value. A partial write cannot turn a later observation into the first one.
//! Nothing in the producer socket protocol can choose or publish this slot.
use super::{Closed, MAX_STORE_BYTES, SeedStore, io_closed};
use crate::budget_sampler::seed::{LiveBaseline, Origin};
use rustix::fs::{self, AtFlags, FileType, Mode, OFlags};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::fs::File;
use std::io::{Read as _, Write as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::Component;
use uuid::Uuid;

const RESERVE: &str = "window.reserve";
const TEMP: &str = ".window.tmp";
const BODY: &str = "window.body";
const LIMIT: u64 = 16 * 1024;
const DIR: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

#[derive(Serialize, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct Status {
    operation: Uuid,
    target: Origin,
    pin: Uuid,
    proof: Proof,
}

#[derive(Serialize, Deserialize, Eq, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Proof {
    Seed,
    Live { checkpoint: String },
}

impl SeedStore {
    /// Returns only an original marker_receipt_id, for confirm_seed_window.
    pub fn window_pin(&self, operation: Uuid, target: Origin) -> Result<Option<Uuid>, Closed> {
        match self.window_status(operation, target)? {
            Some(Status {
                proof: Proof::Seed,
                pin,
                ..
            }) => Ok(Some(pin)),
            Some(_) => Err(Closed::Conflict),
            None => Ok(None),
        }
    }

    /// The trusted actor calls this only after read_seed_window succeeds
    /// before admission. This opaque pin alone is never a successful proof.
    pub fn pin_window(&self, operation: Uuid, target: Origin, pin: Uuid) -> Result<(), Closed> {
        self.publish_status(Status {
            operation,
            target,
            pin,
            proof: Proof::Seed,
        })
    }

    /// Persist the exact initial read. Retain the returned receipt separately
    /// in the restore operation, so a later capture cannot replace it.
    pub fn pin_live(
        &self,
        operation: Uuid,
        target: Origin,
        baseline: &LiveBaseline,
    ) -> Result<Uuid, Closed> {
        let pin = baseline.receipt_id()?;
        let checkpoint = baseline.checkpoint()?;
        LiveBaseline::resume(checkpoint.as_bytes(), operation, target, pin)?;
        self.publish_status(Status {
            operation,
            target,
            pin,
            proof: Proof::Live { checkpoint },
        })?;
        Ok(pin)
    }

    /// A resumed baseline still needs confirm() against the current activation.
    pub fn read_live(
        &self,
        operation: Uuid,
        target: Origin,
        pin: Uuid,
    ) -> Result<LiveBaseline, Closed> {
        let status = self
            .window_status(operation, target)?
            .ok_or(Closed::Partial)?;
        let Proof::Live { checkpoint } = status.proof else {
            return Err(Closed::Conflict);
        };
        if pin != status.pin {
            return Err(Closed::Conflict);
        }
        LiveBaseline::resume(checkpoint.as_bytes(), operation, target, pin)
    }

    fn window_status(&self, operation: Uuid, target: Origin) -> Result<Option<Status>, Closed> {
        let Some(dir) = self.window_directory(operation, target, false)? else {
            return Ok(None);
        };
        read_status(&dir, operation, target)
    }

    fn publish_status(&self, status: Status) -> Result<(), Closed> {
        if status.pin.is_nil() {
            return Err(Closed::Provenance);
        }
        let (op, target) = (status.operation, status.target);
        if let Some(old) = self.window_status(op, target)? {
            return if status == old {
                Ok(())
            } else {
                Err(Closed::Conflict)
            };
        }
        // Even total loss of the status files must not authorize a new
        // observation after the independent step 9 decision was sealed.
        if matches!(status.proof, Proof::Live { .. }) && self.prearchive_exists(op, target)? {
            return Err(Closed::Partial);
        }
        let bytes = serde_json::to_vec(&status).map_err(|_| Closed::Envelope)?;
        let size = bytes.len() as u64;
        if size > LIMIT || self.used()?.saturating_add(size) > MAX_STORE_BYTES {
            return Err(Closed::Cap);
        }
        self.free_ok(size + 32)?;
        let dir = self
            .window_directory(op, target, true)?
            .ok_or(Closed::Partial)?;
        create(&dir, RESERVE, &digest(&bytes))?;
        dir.sync_all().map_err(|e| io_closed(&e))?;
        create(&dir, TEMP, &bytes)?;
        self.free_ok(0)?;
        fs::linkat(&dir, TEMP, &dir, BODY, AtFlags::empty()).map_err(failure)?;
        fs::unlinkat(&dir, TEMP, AtFlags::empty()).map_err(failure)?;
        dir.sync_all().map_err(|e| io_closed(&e))?;
        if read_status(&dir, op, target)? != Some(status) {
            return Err(Closed::Partial);
        }
        Ok(())
    }

    // Traverse from / with no symlink components. All further accesses
    // are relative to the open actor-owned operation directory.
    fn window_directory(
        &self,
        op: Uuid,
        target: Origin,
        create: bool,
    ) -> Result<Option<File>, Closed> {
        target.validate()?;
        if op.is_nil() {
            return Err(Closed::Provenance);
        }
        let mut path = self.root.components();
        if path.next() != Some(Component::RootDir) {
            return Err(Closed::Partial);
        }
        let mut dir = File::from(fs::open("/", DIR, Mode::empty()).map_err(failure)?);
        for part in path {
            let Component::Normal(part) = part else {
                return Err(Closed::Partial);
            };
            dir = File::from(fs::openat(&dir, part, DIR, Mode::empty()).map_err(failure)?);
        }
        private(&dir)?;
        for name in [target.dataset_id.to_string(), op.to_string()] {
            if create {
                match fs::mkdirat(&dir, name.as_str(), Mode::from_raw_mode(0o700)) {
                    Ok(()) | Err(Errno::EXIST) => dir.sync_all().map_err(|e| io_closed(&e))?,
                    Err(e) => return Err(failure(e)),
                }
            }
            dir = match fs::openat(&dir, name.as_str(), DIR, Mode::empty()) {
                Ok(fd) => File::from(fd),
                Err(Errno::NOENT) if !create => return Ok(None),
                Err(e) => return Err(failure(e)),
            };
            private(&dir)?;
        }
        Ok(Some(dir))
    }
}

fn digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::new()
        .chain_update(b"metrilark-window-status-v1\0")
        .chain_update(bytes)
        .finalize()
        .into()
}

fn private(dir: &File) -> Result<(), Closed> {
    let m = dir.metadata().map_err(|e| io_closed(&e))?;
    if !m.is_dir() || m.uid() != rustix::process::geteuid().as_raw() || m.mode() & 0o077 != 0 {
        return Err(Closed::Partial);
    }
    Ok(())
}

fn failure(errno: Errno) -> Closed {
    match errno {
        Errno::NOSPC | Errno::DQUOT => Closed::Cap,
        Errno::EXIST => Closed::Conflict,
        _ => Closed::Partial,
    }
}

fn create(dir: &File, name: &str, bytes: &[u8]) -> Result<(), Closed> {
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut file =
        File::from(fs::openat(dir, name, flags, Mode::from_raw_mode(0o600)).map_err(failure)?);
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|e| io_closed(&e))
}

fn read_file(dir: &File, name: &str, limit: u64) -> Result<Option<Vec<u8>>, Closed> {
    let stat = match fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => stat,
        Err(Errno::NOENT) => return Ok(None),
        Err(e) => return Err(failure(e)),
    };
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Err(Closed::Partial);
    }
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let file = File::from(fs::openat(dir, name, flags, Mode::empty()).map_err(failure)?);
    let m = file.metadata().map_err(|e| io_closed(&e))?;
    if !m.is_file()
        || m.uid() != rustix::process::geteuid().as_raw()
        || m.mode() & 0o7777 != 0o600
        || m.nlink() != 1
        || m.ino() != stat.st_ino
        || m.len() > limit
    {
        return Err(Closed::Partial);
    }
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| io_closed(&e))?;
    if bytes.len() as u64 != m.len() {
        return Err(Closed::Partial);
    }
    Ok(Some(bytes))
}

fn read_status(dir: &File, operation: Uuid, target: Origin) -> Result<Option<Status>, Closed> {
    let reserve = read_file(dir, RESERVE, 32)?;
    if read_file(dir, TEMP, LIMIT)?.is_some() {
        return Err(Closed::Partial);
    }
    let body = read_file(dir, BODY, LIMIT)?;
    let (digest_bytes, bytes) = match (reserve, body) {
        (None, None) => return Ok(None),
        (Some(hash), Some(bytes)) if hash.len() == 32 => (hash, bytes),
        _ => return Err(Closed::Partial),
    };
    if digest(&bytes).as_slice() != digest_bytes {
        return Err(Closed::Partial);
    }
    let status: Status = serde_json::from_slice(&bytes).map_err(|_| Closed::Partial)?;
    if status.pin.is_nil() || serde_json::to_vec(&status).map_err(|_| Closed::Partial)? != bytes {
        return Err(Closed::Partial);
    }
    if status.operation != operation || status.target != target {
        return Err(Closed::Conflict);
    }
    // A racing retry can see the published name before the writer's fsync.
    dir.sync_all().map_err(|e| io_closed(&e))?;
    Ok(Some(status))
}

#[cfg(test)]
#[path = "window_pin_tests.rs"]
mod tests;

#[path = "prearchive.rs"]
mod prearchive;

#[path = "hours_pin.rs"]
mod hours_pin;

#[path = "pause.rs"]
mod pause;

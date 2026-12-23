//! What a rejoin must not lose with the volume it wipes (decision
//! 2026-12-17 on 4-08 S19b), kept in the operator's state directory, one
//! file per slot: the retired record of the old writer (written after the
//! retirement, before the wipe) and, once the base backup is done, the
//! candidate it registers as. A retry that finds the slot empty resumes
//! from it; it is removed only after the register. Without it an empty slot
//! has no proof that its old writer was fenced and retired: CLOSED
//! `old_record_missing`, the manual runbook path.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::Stopped;
use crate::restore::core::allocator::Candidate;
use crate::restore::core::host_record::{HostRecord, Slot, State};

const VERSION: u8 = 1;
const IO_FAILED: Stopped = Stopped::Retry("rejoin_snapshot_io");

/// One rejoin's durable state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RejoinState {
    pub operation: Uuid,
    pub assignment: Uuid,
    pub retired: HostRecord,
    /// Set after the base backup, before the register.
    pub candidate: Option<Candidate>,
}

/// The snapshot file of one slot's rejoin, and the lock that keeps two
/// rejoins of the slot from running at once.
#[derive(Clone, Debug)]
pub struct RetiredSnapshot {
    directory: PathBuf,
    slot: Slot,
}

/// Held for a whole rejoin run.
#[derive(Debug)]
pub struct RejoinLock(#[allow(dead_code)] File);

impl RetiredSnapshot {
    pub fn new(directory: impl Into<PathBuf>, slot: Slot) -> Self {
        Self {
            directory: directory.into(),
            slot,
        }
    }

    pub fn lock(&self) -> Result<RejoinLock, Stopped> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.path("lock"))
            .map_err(|_| IO_FAILED)?;
        match file.try_lock() {
            Ok(()) => Ok(RejoinLock(file)),
            Err(fs::TryLockError::WouldBlock) => Err(Stopped::Retry("rejoin_running")),
            Err(fs::TryLockError::Error(_)) => Err(IO_FAILED),
        }
    }

    /// Durable before it returns: temporary file, fsync, rename, directory fsync.
    pub fn write(&self, state: &RejoinState) -> Result<(), Stopped> {
        let retired = &state.retired;
        if retired.slot != self.slot
            || retired.state != State::Retired
            || !retired.is_well_formed()
            || state
                .candidate
                .as_ref()
                .is_some_and(|candidate| candidate.target != self.slot)
        {
            return Err(Stopped::Closed("rejoin_snapshot_invalid"));
        }
        let bytes = serde_json::to_vec(&Stored::from(state)).map_err(|_| IO_FAILED)?;
        atomic_write(&self.directory, &self.file_name("snapshot"), &bytes).map_err(|_| IO_FAILED)
    }

    /// The state a previous run left, if any; only a valid one of this slot.
    pub fn read(&self) -> Result<Option<RejoinState>, Stopped> {
        let bytes = match fs::read(self.path("snapshot")) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(IO_FAILED),
        };
        let corrupt = Stopped::Closed("rejoin_snapshot_corrupt");
        let stored: Stored = serde_json::from_slice(&bytes).map_err(|_| corrupt.clone())?;
        let state = stored.into_state().ok_or(corrupt.clone())?;
        let valid = state.retired.slot == self.slot
            && state.retired.state == State::Retired
            && state
                .candidate
                .as_ref()
                .is_none_or(|candidate| candidate.target == self.slot);
        if !valid {
            return Err(corrupt);
        }
        Ok(Some(state))
    }

    /// After the register; an absent snapshot counts as removed.
    pub fn remove(&self) -> Result<(), Stopped> {
        match fs::remove_file(self.path("snapshot")) {
            Ok(()) => File::open(&self.directory)
                .and_then(|directory| directory.sync_all())
                .map_err(|_| IO_FAILED),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err(IO_FAILED),
        }
    }

    fn file_name(&self, kind: &str) -> String {
        format!("rejoin-{}.{kind}", self.slot.as_str())
    }

    fn path(&self, kind: &str) -> PathBuf {
        self.directory.join(self.file_name(kind))
    }
}

/// The file format, version 1; the record keeps its own strict encoding.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    version: u8,
    operation: Uuid,
    assignment: Uuid,
    retired: String,
    candidate: Option<StoredCandidate>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredCandidate {
    target: String,
    target_incarnation: Uuid,
    assignment: Uuid,
    expected_assignment: Option<Uuid>,
    receipt_sha256: String,
}

impl From<&RejoinState> for Stored {
    fn from(state: &RejoinState) -> Self {
        Self {
            version: VERSION,
            operation: state.operation,
            assignment: state.assignment,
            retired: String::from_utf8_lossy(&state.retired.encode()).into_owned(),
            candidate: state.candidate.as_ref().map(|candidate| StoredCandidate {
                target: candidate.target.as_str().to_owned(),
                target_incarnation: candidate.target_incarnation,
                assignment: candidate.assignment,
                expected_assignment: candidate.expected_assignment,
                receipt_sha256: candidate.receipt_sha256.clone(),
            }),
        }
    }
}

impl Stored {
    fn into_state(self) -> Option<RejoinState> {
        if self.version != VERSION {
            return None;
        }
        let candidate = match self.candidate {
            None => None,
            Some(stored) => Some(Candidate {
                target: Slot::parse(&stored.target)?,
                target_incarnation: stored.target_incarnation,
                assignment: stored.assignment,
                expected_assignment: stored.expected_assignment,
                receipt_sha256: stored.receipt_sha256,
            }),
        };
        Some(RejoinState {
            operation: self.operation,
            assignment: self.assignment,
            retired: HostRecord::decode(self.retired.as_bytes()).ok()?,
            candidate,
        })
    }
}

pub(crate) fn atomic_write(directory: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    // A fresh name and create_new (O_EXCL): an existing file or a link
    // planted at the temporary name is never opened, let alone truncated.
    let temporary = directory.join(format!(".{name}.{}.tmp", Uuid::new_v4().simple()));
    {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    fs::rename(&temporary, directory.join(name))?;
    File::open(directory)?.sync_all()
}

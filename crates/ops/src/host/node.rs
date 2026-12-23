//! This node as the host binary sees it: the one journal slot it carries
//! (`/etc/metrilark/compose-profiles`, as `infra/hosts/compose.sh` reads
//! it), that slot's directory on the journal LV, and root's own state
//! directory for the rejoin markers.
//!
//! The slot directory belongs to the slot's Postgres account, so root
//! keeps nothing of its own there (review of S19d, blocker 1): the markers
//! live under `/var/lib/metrilark-host/<slot>`, and the wipe works only
//! through directory handles ([`super::handles`]). `host.lock` and
//! `host.record` stay in the slot directory, where journal-init takes the
//! same lock; their store opens both without following a link.

use std::fs;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use uuid::Uuid;

use super::HostError;
use super::handles::{Directory, HandleError, read_owned, read_regular};
use crate::fencing::node_step::parse_operation;
use crate::restore::core::host_record::{HostRecord, RecordError, RecordStore, Slot};

/// The live rejoin session's operation, written under the record lock.
pub const SESSION: &str = "rejoin.session";
/// The rejoin that retired this slot's record, written before the retire.
pub const RETIRED: &str = "rejoin.retired";
/// The rejoin that wiped this slot, written before the wipe.
pub const WIPED: &str = "rejoin.wiped";
/// The operation whose `close-services` or `stop-writers` last closed this
/// node's writers; cleared when a writer is opened again.
pub const CLOSED: &str = "rejoin.closed";
/// What a wipe destroys besides PGDATA's contents: the e1 bootstrap files
/// of journal-init and, last, the record, so a wipe cut short leaves the
/// record that says the slot is not free (review of the node program,
/// item 3). `host.lock` stays.
const DESTROYED: [&str; 3] = ["bootstrap.intent", "bootstrap.receipt", "host.record"];
/// A marker is one hyphenated UUID and a newline.
const MAX_MARKER: usize = 64;
/// Root's own word on what this node is, next to the profiles file
/// (`/etc/metrilark/node-environment`): one environment name and a newline.
const ENVIRONMENT_FILE: &str = "node-environment";
const MAX_ENVIRONMENT: usize = 64;
/// How often a session's end looks again for a free slot-change lock.
const SETTLE_POLL: std::time::Duration = std::time::Duration::from_millis(50);

/// The critical section belongs to the slot operation. A duplicate
/// descriptor (including a transient fork before exec) can outlive it.
pub(super) struct SlotChange(fs::File);

impl SlotChange {
    pub(super) fn directory(&self) -> &fs::File {
        &self.0
    }
}

impl Drop for SlotChange {
    fn drop(&mut self) {
        // Closing the handle alone only releases the last reference.
        // If explicit unlock fails the descriptor still closes on drop.
        let _ = self.0.unlock();
    }
}

/// The accounts that own each slot's directory (`journal.slot_*_uid` of
/// `infra/envs/*/values.toml`, created by `infra/hosts/apply.sh`).
#[derive(Clone, Copy, Debug)]
pub struct SlotOwners {
    pub slot_a: u32,
    pub slot_b: u32,
}

impl SlotOwners {
    pub(super) const fn of(self, slot: Slot) -> u32 {
        match slot {
            Slot::A => self.slot_a,
            Slot::B => self.slot_b,
        }
    }
}

/// Where a node keeps what the host binary reads.
#[derive(Clone, Debug)]
pub struct NodePaths {
    pub profiles: PathBuf,
    pub journal_root: PathBuf,
    /// Root's own directory; one subdirectory per slot holds its markers.
    pub state_root: PathBuf,
    /// Root on a node: the only owner the profiles file and the state
    /// directories may have, since whoever can rewrite them decides which
    /// slot the binary may wipe.
    pub root: u32,
    pub slot_owners: SlotOwners,
}

impl NodePaths {
    pub fn production() -> Self {
        Self {
            profiles: PathBuf::from("/etc/metrilark/compose-profiles"),
            journal_root: PathBuf::from("/srv/journal"),
            state_root: PathBuf::from("/var/lib/metrilark-host"),
            root: 0,
            slot_owners: SlotOwners {
                slot_a: 2101,
                slot_b: 2102,
            },
        }
    }
}

/// The slot this node carries and its directory.
#[derive(Clone, Debug)]
pub struct Node {
    pub slot: Slot,
    pub slot_dir: PathBuf,
    /// Root's directory of this slot's rejoin markers.
    pub state_dir: PathBuf,
    environment_file: PathBuf,
    slot_owner: u32,
    root: u32,
}

impl Node {
    /// Reads the node's own slot; refused when it is not exactly one.
    pub fn load(paths: &NodePaths) -> Result<Self, HostError> {
        let unreadable = HostError::Refused("node_slot_unknown");
        let metadata = fs::symlink_metadata(&paths.profiles).map_err(|_| unreadable)?;
        let trusted = metadata.is_file()
            && metadata.len() <= 64
            && metadata.uid() == paths.root
            && metadata.permissions().mode() & 0o022 == 0;
        if !trusted {
            return Err(unreadable);
        }
        let text = fs::read_to_string(&paths.profiles).map_err(|_| unreadable)?;
        let slot = match text.trim_end_matches('\n') {
            "journal-a" => Slot::A,
            "journal-b" => Slot::B,
            _ => return Err(unreadable),
        };
        let state_dir = paths.state_root.join(slot.as_str());
        for directory in [&paths.state_root, &state_dir] {
            if !root_only(directory, paths.root) {
                return Err(HostError::Refused("host_state_dir_untrusted"));
            }
        }
        Ok(Self {
            slot,
            slot_dir: paths.journal_root.join(slot.as_str()),
            state_dir,
            environment_file: paths.profiles.with_file_name(ENVIRONMENT_FILE),
            slot_owner: paths.slot_owners.of(slot),
            root: paths.root,
        })
    }

    /// Steps name a slot only to have it checked against this node's.
    pub fn own(&self, slot: Slot) -> Result<(), HostError> {
        if slot == self.slot {
            Ok(())
        } else {
            Err(HostError::Refused("slot_not_on_this_node"))
        }
    }

    /// Root's store: never creates `host.lock`, hands records to the slot's account.
    pub fn store(&self) -> RecordStore {
        RecordStore::of_slot_owner(&self.slot_dir, self.slot_owner)
    }

    pub(super) fn state_owner(&self) -> u32 {
        self.root
    }

    /// Recovery steps run only where this node's own root-owned
    /// `node-environment` file, next to the profiles file, says `test`
    /// (review of the recovery channel, item 4). The recovery registration
    /// cannot say so for the node: an absent file is not a test node.
    ///
    /// The file is opened once, without following a link, and its owner,
    /// mode, type and size are checked on that descriptor before it is
    /// read; every directory above it must be root's and writable by no
    /// one else (review of the node program, item 1).
    pub fn require_test_environment(&self) -> Result<(), HostError> {
        let refused = HostError::Refused("node_environment_not_test");
        let path = trusted_path(&self.environment_file, self.root).ok_or(refused)?;
        let bytes = read_owned(&path, MAX_ENVIRONMENT, self.root)
            .ok()
            .flatten()
            .ok_or(refused)?;
        match bytes.strip_suffix(b"\n").unwrap_or(&bytes) {
            b"test" => Ok(()),
            _ => Err(refused),
        }
    }

    /// The slot's record as a step reads it: a record that is no regular
    /// file, or no record at all, is refused; only I/O is retried.
    pub fn record(&self) -> Result<Option<HostRecord>, HostError> {
        self.store().read().map_err(|error| match error {
            RecordError::Corrupt => HostError::Refused("host_record_corrupt"),
            RecordError::Busy | RecordError::Io(_) => HostError::Retry("host_record_io"),
        })
    }

    /// Where PGDATA is; the wipe never goes through this path.
    pub fn pgdata(&self) -> PathBuf {
        self.slot_dir.join("pgdata")
    }

    pub fn socket_dir(&self) -> PathBuf {
        self.slot_dir.join("run")
    }

    pub(super) fn pin_socket(&self, name: &str) -> Result<std::os::fd::OwnedFd, HostError> {
        Directory::open(&self.slot_dir, self.slot_owner)
            .and_then(|slot| slot.child("run", self.slot_owner))
            .and_then(|run| run.pin_socket(name, self.slot_owner))
            .map_err(|error| match error {
                HandleError::Unsafe(_) => HostError::Refused("journal_socket_untrusted"),
                HandleError::Io(_) => HostError::Retry("journal_socket_missing"),
            })
    }

    pub fn marker(&self, name: &str) -> Result<Option<Uuid>, HostError> {
        let bytes = match read_regular(&self.state_dir.join(name), MAX_MARKER) {
            Ok(bytes) => bytes,
            Err(HandleError::Unsafe(_)) => {
                return Err(HostError::Refused("rejoin_marker_unreadable"));
            }
            Err(HandleError::Io(_)) => return Err(HostError::Retry("rejoin_marker_unreadable")),
        };
        bytes
            .map(|bytes| {
                std::str::from_utf8(&bytes)
                    .ok()
                    .and_then(|text| text.strip_suffix('\n'))
                    .and_then(|text| parse_operation(text).ok())
                    .ok_or(HostError::Refused("rejoin_marker_unreadable"))
            })
            .transpose()
    }

    pub fn set_marker(&self, name: &str, operation: Uuid) -> Result<(), HostError> {
        let line = format!("{}\n", operation.hyphenated());
        self.state()?
            .write_atomically(name, line.as_bytes())
            .map_err(|_| HostError::Refused("rejoin_marker_unwritable"))
    }

    pub fn clear_marker(&self, name: &str) -> Result<(), HostError> {
        let state = self.state()?;
        state
            .remove(name)
            .and_then(|()| state.sync())
            .map_err(|_| HostError::Fault("rejoin_marker_unremovable"))
    }

    /// Serialize only changes to the record and the wipe across the two
    /// separate forced commands. A new session may not initialize its
    /// marker while an earlier wipe is still in flight.
    pub(super) fn changing_slot(&self) -> Result<SlotChange, HostError> {
        let directory = self.state_handle()?;
        directory
            .try_lock()
            .map_err(|_| HostError::Retry("slot_change_busy"))?;
        Ok(SlotChange(directory))
    }

    /// Waits until no slot change (a wipe above all) is in flight, and
    /// holds the next one off while the caller lets go of `host.lock`
    /// (review of S19d, F2). The wait ends after `limit` with a retry
    /// (review of the node program, B3), so a stuck holder cannot keep
    /// the session and its lock forever. `Ok(None)` when the lock cannot
    /// be taken at all; the session then ends as before, with nothing
    /// better to do.
    pub(super) fn slot_settled(
        &self,
        limit: std::time::Duration,
    ) -> Result<Option<SlotChange>, HostError> {
        let Ok(directory) = self.state_handle() else {
            return Ok(None);
        };
        let deadline = std::time::Instant::now() + limit;
        loop {
            match directory.try_lock() {
                Ok(()) => return Ok(Some(SlotChange(directory))),
                Err(fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(SETTLE_POLL);
                }
                Err(fs::TryLockError::WouldBlock) => {
                    return Err(HostError::Retry("slot_change_unsettled"));
                }
                Err(fs::TryLockError::Error(_)) => return Ok(None),
            }
        }
    }

    fn state_handle(&self) -> Result<fs::File, HostError> {
        use rustix::fs::{Mode, OFlags, open};
        open(
            &self.state_dir,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map(fs::File::from)
        .map_err(|_| HostError::Refused("host_state_dir_untrusted"))
    }

    /// Keep a lock on the marker as long as this session owns host.lock.
    /// After an abrupt disconnect the marker can outlive the session and
    /// journal-init may take host.lock for reasons unrelated to rejoin.
    pub(super) fn start_session(&self, operation: Uuid) -> Result<fs::File, HostError> {
        let _change = self.changing_slot()?;
        self.set_marker(SESSION, operation)?;
        let marker = self.session_file()?;
        marker
            .try_lock()
            .map_err(|_| HostError::Retry("rejoin_marker_busy"))?;
        Ok(marker)
    }

    fn session_file(&self) -> Result<fs::File, HostError> {
        fs::File::open(self.state_dir.join(SESSION))
            .map_err(|_| HostError::Refused("rejoin_session_absent"))
    }

    /// A rejoin session of `operation` holds this slot's record lock now.
    pub fn session_held_by(&self, operation: Uuid) -> Result<(), HostError> {
        match self.store().lock() {
            Ok(_free) => return Err(HostError::Refused("rejoin_session_absent")),
            Err(RecordError::Busy) if self.marker(SESSION)? == Some(operation) => {}
            Err(RecordError::Busy) => {
                return Err(HostError::Refused("rejoin_session_of_another_operation"));
            }
            Err(RecordError::Corrupt) => return Err(HostError::Refused("host_lock_not_a_file")),
            Err(RecordError::Io(std::io::ErrorKind::NotFound)) => {
                return Err(HostError::Refused("host_lock_absent"));
            }
            Err(RecordError::Io(_)) => return Err(HostError::Retry("host_record_io")),
        }
        match self.session_file()?.try_lock() {
            Err(fs::TryLockError::WouldBlock) => Ok(()),
            Ok(()) => Err(HostError::Refused("rejoin_session_absent")),
            Err(fs::TryLockError::Error(_)) => Err(HostError::Retry("host_record_io")),
        }
    }

    /// PGDATA emptied (the directory, its owner and mode kept) and the
    /// record and bootstrap files removed, all through the handles of the
    /// slot directory and PGDATA opened once and checked: nothing behind a
    /// link is followed and no mount point is crossed.
    ///
    /// Bounded by `deadline` (review of the node program, item 3): the
    /// wipe passes the end of its own budget, which comes before the end
    /// of a rejoin session's wait for it ([`super::session::SETTLE_LIMIT`]),
    /// so the session never lets go of `host.lock` while PGDATA is still
    /// being removed. Cut short, it is a retry with the record still there.
    pub fn destroy(&self, deadline: std::time::Instant) -> Result<(), HostError> {
        let (slot, pgdata) = self.slot_handles()?;
        pgdata.empty(deadline).map_err(wipe_error)?;
        for name in DESTROYED {
            slot.remove(name).map_err(wipe_error)?;
        }
        slot.sync().map_err(wipe_error)
    }

    /// PGDATA's handle for a read: refused when it is not a real directory
    /// of the slot's account on the slot directory's file system.
    pub(super) fn pgdata_dir(&self) -> Result<Directory, HostError> {
        Directory::open(&self.slot_dir, self.slot_owner)
            .and_then(|slot| slot.child("pgdata", self.slot_owner))
            .map_err(|error| match error {
                HandleError::Unsafe(_) => HostError::Refused("pgdata_untrusted"),
                HandleError::Io(_) => HostError::Retry("pgdata_unreadable"),
            })
    }

    pub fn pgdata_is_empty(&self) -> Result<bool, HostError> {
        let (_, pgdata) = self.slot_handles()?;
        pgdata
            .is_empty()
            .map_err(|_| HostError::Retry("pgdata_unreadable"))
    }
}

impl Node {
    /// The slot directory and its PGDATA: real directories of the slot's
    /// account on one file system.
    fn slot_handles(&self) -> Result<(Directory, Directory), HostError> {
        let slot = Directory::open(&self.slot_dir, self.slot_owner).map_err(slot_error)?;
        let pgdata = slot.child("pgdata", self.slot_owner).map_err(slot_error)?;
        Ok((slot, pgdata))
    }

    fn state(&self) -> Result<Directory, HostError> {
        Directory::open(&self.state_dir, self.root)
            .map_err(|_| HostError::Refused("host_state_dir_untrusted"))
    }
}

/// Only the unit tests' scratch nodes live under a sticky directory of
/// uid 0 (`/tmp` on Linux); a node's own files never do, so the built
/// program has no such exception (review round 2, F2).
const STICKY_ROOT_TRUSTED: bool = cfg!(test);

/// `path` with its directory resolved, when every directory from the root
/// down to it is a real directory of `root` (or of uid 0) that nobody else
/// may write to. In unit tests only, a sticky directory of uid 0 passes
/// too ([`STICKY_ROOT_TRUSTED`]).
fn trusted_path(path: &Path, root: u32) -> Option<PathBuf> {
    let directory = fs::canonicalize(path.parent()?).ok()?;
    let trusted = directory.ancestors().all(|ancestor| {
        fs::symlink_metadata(ancestor).is_ok_and(|metadata| {
            let owner = metadata.uid();
            let mode = metadata.permissions().mode();
            metadata.is_dir()
                && (owner == root || owner == 0)
                && (mode & 0o022 == 0 || (STICKY_ROOT_TRUSTED && owner == 0 && mode & 0o1000 != 0))
        })
    });
    if !trusted {
        return None;
    }
    Some(directory.join(path.file_name()?))
}

/// A real directory of `root` that nobody else may write to.
fn root_only(path: &Path, root: u32) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| {
        metadata.is_dir() && metadata.uid() == root && metadata.permissions().mode() & 0o022 == 0
    })
}

fn slot_error(error: HandleError) -> HostError {
    match error {
        HandleError::Unsafe(_) => HostError::Refused("slot_dir_not_a_directory"),
        HandleError::Io(_) => HostError::Retry("slot_dir_unreadable"),
    }
}

fn wipe_error(error: HandleError) -> HostError {
    match error {
        HandleError::Unsafe(_) => HostError::Refused("wipe_refused_unsafe_entry"),
        HandleError::Io(_) => HostError::Retry("wipe_incomplete"),
    }
}

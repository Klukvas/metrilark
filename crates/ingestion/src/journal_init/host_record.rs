//! Host record of one journal slot (ADR-0001 §4а, 4-07 S13).
//!
//! The record lives on the slot volume, outside PGDATA, PG backups, CP PITR
//! and basebackup copies: losing PGDATA must not be able to mint another e1,
//! and a lost record is CLOSED rather than rebuilt from the database. Every
//! change holds an exclusive lock on `host.lock`, then replaces `host.record`
//! atomically: temporary file, fsync, rename, fsync of the directory.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _, Write};
use std::path::{Path, PathBuf};

use uuid::Uuid;

pub const RECORD_NAME: &str = "host.record";
pub const LOCK_NAME: &str = "host.lock";
const FORMAT: &str = "MLHR1";
/// The largest record file read; a record is well under 1 KiB.
pub const MAX_RECORD_BYTES: u64 = 4096;
/// `journal_meta.generation` CHECK (1..=8388607).
pub const MAX_GENERATION: i32 = 8_388_607;

/// The two fixed physical slots of a dataset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    A,
    B,
}

impl Slot {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::A => "slot_a",
            Self::B => "slot_b",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "slot_a" => Some(Self::A),
            "slot_b" => Some(Self::B),
            _ => None,
        }
    }
}

/// `retired`/`eligible`/`consuming`/`active` of ADR-0001 §4а.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Retired,
    Eligible,
    Consuming,
    Active,
}

impl State {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Retired => "retired",
            Self::Eligible => "eligible",
            Self::Consuming => "consuming",
            Self::Active => "active",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "retired" => Some(Self::Retired),
            "eligible" => Some(Self::Eligible),
            "consuming" => Some(Self::Consuming),
            "active" => Some(Self::Active),
            _ => None,
        }
    }
}

/// One slot's record. `generation`/`activation` name the generation this
/// volume serves (`active`, `retired`) or the parent it was assigned from
/// (`eligible`, `consuming`); `child_generation` is set only while consuming
/// and after it. `receipt_sha256` is the e1 bootstrap digest of the dataset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostRecord {
    pub slot: Slot,
    pub dataset: Uuid,
    pub volume_incarnation: Uuid,
    pub state: State,
    pub generation: i32,
    pub activation: Uuid,
    pub child_generation: Option<i32>,
    pub assignment: Option<Uuid>,
    pub operation: Option<Uuid>,
    pub receipt_sha256: String,
    /// Registration proof `L` (primary flush LSN the target replayed), text.
    pub registered_lsn: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum RecordError {
    /// Another process holds `host.lock`.
    Busy,
    /// The file exists but is not exactly one well-formed record.
    Corrupt,
    Io(io::ErrorKind),
}

impl fmt::Display for RecordError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy => formatter.write_str("host_record_busy"),
            Self::Corrupt => formatter.write_str("host_record_corrupt"),
            Self::Io(kind) => write!(formatter, "host_record_io:{kind:?}"),
        }
    }
}

impl std::error::Error for RecordError {}

impl From<io::Error> for RecordError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.kind())
    }
}

impl HostRecord {
    /// The record a fresh e1 bootstrap leaves on slot_a.
    pub fn bootstrap(
        dataset: Uuid,
        incarnation: Uuid,
        activation: Uuid,
        receipt_sha256: &str,
    ) -> Self {
        Self {
            slot: Slot::A,
            dataset,
            volume_incarnation: incarnation,
            state: State::Active,
            generation: 1,
            activation,
            child_generation: None,
            assignment: None,
            operation: None,
            receipt_sha256: receipt_sha256.to_owned(),
            registered_lsn: None,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let optional = |value: Option<String>| value.unwrap_or_else(|| "-".to_owned());
        format!(
            "{FORMAT}\nslot={}\ndataset_id={}\nvolume_incarnation={}\nstate={}\ngeneration={}\nactivation_id={}\n\
             child_generation={}\nassignment_id={}\noperation_id={}\nreceipt_sha256={}\nregistered_lsn={}\n",
            self.slot.as_str(),
            self.dataset,
            self.volume_incarnation,
            self.state.as_str(),
            self.generation,
            self.activation,
            optional(self.child_generation.map(|value| value.to_string())),
            optional(self.assignment.map(|value| value.to_string())),
            optional(self.operation.map(|value| value.to_string())),
            self.receipt_sha256,
            optional(self.registered_lsn.clone()),
        )
        .into_bytes()
    }

    /// Strict: the exact keys in the exact order, canonical values, and the
    /// shape every state requires. Anything else is `Corrupt`.
    pub fn decode(bytes: &[u8]) -> Result<Self, RecordError> {
        let text = std::str::from_utf8(bytes).map_err(|_| RecordError::Corrupt)?;
        let body = text.strip_suffix('\n').ok_or(RecordError::Corrupt)?;
        let mut lines = body.split('\n');
        if lines.next() != Some(FORMAT) {
            return Err(RecordError::Corrupt);
        }
        let mut field = |key: &str| -> Result<&str, RecordError> {
            lines
                .next()
                .and_then(|line| line.strip_prefix(key))
                .and_then(|line| line.strip_prefix('='))
                .ok_or(RecordError::Corrupt)
        };
        let record = Self {
            slot: Slot::parse(field("slot")?).ok_or(RecordError::Corrupt)?,
            dataset: uuid(field("dataset_id")?)?,
            volume_incarnation: uuid(field("volume_incarnation")?)?,
            state: State::parse(field("state")?).ok_or(RecordError::Corrupt)?,
            generation: generation(field("generation")?)?,
            activation: uuid(field("activation_id")?)?,
            child_generation: optional(field("child_generation")?, generation)?,
            assignment: optional(field("assignment_id")?, uuid)?,
            operation: optional(field("operation_id")?, uuid)?,
            receipt_sha256: digest(field("receipt_sha256")?)?,
            registered_lsn: optional(field("registered_lsn")?, lsn)?,
        };
        if lines.next().is_some() || !record.is_well_formed() || record.encode() != bytes {
            return Err(RecordError::Corrupt);
        }
        Ok(record)
    }

    /// The fields each state carries; a child is always the next generation.
    pub fn is_well_formed(&self) -> bool {
        let next = self
            .generation
            .checked_add(1)
            .filter(|next| *next <= MAX_GENERATION);
        let generation_ok = (1..=MAX_GENERATION).contains(&self.generation);
        let shape = match self.state {
            State::Eligible => {
                self.child_generation.is_none()
                    && self.assignment.is_some()
                    && self.operation.is_none()
                    && self.registered_lsn.is_some()
            }
            State::Consuming => {
                self.child_generation.is_some()
                    && self.child_generation == next
                    && self.assignment.is_some()
                    && self.operation.is_some()
                    && self.registered_lsn.is_some()
            }
            State::Active | State::Retired => self.child_generation.is_none(),
        };
        generation_ok && shape
    }
}

fn uuid(text: &str) -> Result<Uuid, RecordError> {
    let value = Uuid::parse_str(text).map_err(|_| RecordError::Corrupt)?;
    if value.to_string() == text {
        Ok(value)
    } else {
        Err(RecordError::Corrupt)
    }
}

fn generation(text: &str) -> Result<i32, RecordError> {
    let value: i32 = text.parse().map_err(|_| RecordError::Corrupt)?;
    if value.to_string() == text && (1..=MAX_GENERATION).contains(&value) {
        Ok(value)
    } else {
        Err(RecordError::Corrupt)
    }
}

fn digest(text: &str) -> Result<String, RecordError> {
    if text.len() == 64
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        Ok(text.to_owned())
    } else {
        Err(RecordError::Corrupt)
    }
}

fn lsn(text: &str) -> Result<String, RecordError> {
    parse_lsn(text)
        .map(|_| text.to_owned())
        .ok_or(RecordError::Corrupt)
}

fn optional<T>(
    text: &str,
    parse: impl Fn(&str) -> Result<T, RecordError>,
) -> Result<Option<T>, RecordError> {
    if text == "-" {
        Ok(None)
    } else {
        parse(text).map(Some)
    }
}

/// `pg_lsn` text `X/Y` (uppercase hex as PostgreSQL prints it) as a number.
pub fn parse_lsn(text: &str) -> Option<u64> {
    let (high, low) = text.split_once('/')?;
    let hex = |part: &str| {
        (!part.is_empty()
            && part.len() <= 8
            && part
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'A'..=b'F')))
        .then(|| u32::from_str_radix(part, 16).ok())
        .flatten()
    };
    Some((u64::from(hex(high)?) << 32) | u64::from(hex(low)?))
}

/// The record directory of one slot volume.
#[derive(Clone, Debug)]
pub struct RecordStore {
    directory: PathBuf,
    /// `Some(uid)` when root works on another account's slot directory
    /// (`metrilark-host`, review of S19d, F4): `host.lock` is created only
    /// by that account itself, never by root (a root-owned lock would lock
    /// journal-init out of its own slot), and a written record is handed
    /// to the slot's account.
    slot_owner: Option<u32>,
}

/// The mode of a written `host.record`, 0644: the record is no secret,
/// and the slot's account, root and the node's checks read it.
fn record_mode() -> rustix::fs::Mode {
    use rustix::fs::Mode;
    Mode::RUSR | Mode::WUSR | Mode::RGRP | Mode::ROTH
}
/// Attempts at a fresh temporary name before the write gives up.
const TEMPORARY_ATTEMPTS: usize = 4;

/// How [`open_no_follow`] opens a file.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Read,
    /// Read-write; an absent lock is an error.
    Lock,
    /// Read-write, created if absent: only the slot's own account.
    CreateLock,
}

/// Exclusive hold on `host.lock`; released on drop.
#[derive(Debug)]
pub struct RecordLock {
    store: RecordStore,
    file: File,
}

impl RecordStore {
    /// The slot account's own store (journal-init): it may create `host.lock`.
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
            slot_owner: None,
        }
    }

    /// Root's view of a slot directory that belongs to `slot_owner`: an
    /// absent `host.lock` is `Io(NotFound)` unless this process runs as
    /// `slot_owner` (the lock then belongs to the right account anyway),
    /// and a replaced record is owned by `slot_owner`.
    pub fn of_slot_owner(directory: impl Into<PathBuf>, slot_owner: u32) -> Self {
        Self {
            directory: directory.into(),
            slot_owner: Some(slot_owner),
        }
    }

    /// Non-blocking: a second holder gets `Busy`, never waits.
    ///
    /// The slot directory belongs to the slot's account while root may take
    /// the lock too (`metrilark-host`, 4-08 S19d): a link at `host.lock` is
    /// never followed and anything but a regular file is `Corrupt`.
    pub fn lock(&self) -> Result<RecordLock, RecordError> {
        let euid = rustix::process::geteuid().as_raw();
        let access = match self.slot_owner {
            Some(owner) if owner != euid => Access::Lock,
            _ => Access::CreateLock,
        };
        let file = open_no_follow(&self.directory.join(LOCK_NAME), access)?;
        // Only the slot's account creates the lock (review of the node
        // program, B4): a lock of any other owner, root's above all, was
        // planted or left by an old install and would lock journal-init
        // out, so root refuses it as it refuses a lock that is no file.
        if let Some(owner) = self.slot_owner {
            let stat = rustix::fs::fstat(&file).map_err(io::Error::from)?;
            if stat.st_uid != owner {
                return Err(RecordError::Corrupt);
            }
        }
        match file.try_lock() {
            Ok(()) => Ok(RecordLock {
                store: self.clone(),
                file,
            }),
            Err(fs::TryLockError::WouldBlock) => Err(RecordError::Busy),
            Err(fs::TryLockError::Error(error)) => Err(error.into()),
        }
    }

    /// Reads without the lock: a reader sees the old or the new file, never a part.
    /// Like the lock, never through a link, and capped: a FIFO, a device
    /// or an oversized file is `Corrupt` before anything is read.
    pub fn read(&self) -> Result<Option<HostRecord>, RecordError> {
        let file = match open_no_follow(&self.directory.join(RECORD_NAME), Access::Read) {
            Ok(file) => file,
            Err(RecordError::Io(io::ErrorKind::NotFound)) => return Ok(None),
            Err(error) => return Err(error),
        };
        let mut bytes = Vec::new();
        // One byte over the cap tells a file that grew after the check.
        file.take(MAX_RECORD_BYTES + 1).read_to_end(&mut bytes)?;
        if u64::try_from(bytes.len()).map_or(true, |length| length > MAX_RECORD_BYTES) {
            return Err(RecordError::Corrupt);
        }
        HostRecord::decode(&bytes).map(Some)
    }
}

impl Drop for RecordLock {
    fn drop(&mut self) {
        // Release at the end of the critical section even when a child
        // still holds a duplicate between fork and exec.
        let _ = self.file.unlock();
    }
}

impl RecordLock {
    pub fn read(&self) -> Result<Option<HostRecord>, RecordError> {
        self.store.read()
    }

    /// Durable before it returns: the next step may rely on the new state.
    pub fn replace(&self, record: &HostRecord) -> Result<(), RecordError> {
        if !record.is_well_formed() {
            return Err(RecordError::Corrupt);
        }
        write_record(
            &self.store.directory,
            &record.encode(),
            self.store.slot_owner,
        )
    }
}

/// `host.record` replaced through a handle of its directory (review of
/// S19d, F4): the slot's account owns that directory, so a temporary name
/// it could guess (and pre-create to block the replace) is never used, and
/// no path is resolved again after the directory is opened.
fn write_record(directory: &Path, bytes: &[u8], owner: Option<u32>) -> Result<(), RecordError> {
    use rustix::fs::{
        AtFlags, CWD, Mode, OFlags, fchmod, fchown, fsync, openat, renameat, unlinkat,
    };
    let handle = openat(
        CWD,
        directory,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|errno| match errno {
        rustix::io::Errno::LOOP | rustix::io::Errno::NOTDIR => RecordError::Corrupt,
        errno => io::Error::from(errno).into(),
    })?;
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut created = None;
    for _ in 0..TEMPORARY_ATTEMPTS {
        let name = format!(".{RECORD_NAME}.{:032x}.tmp", rand::random::<u128>());
        match openat(&handle, name.as_str(), flags, Mode::from_raw_mode(0o600)) {
            Ok(fd) => {
                created = Some((name, fd));
                break;
            }
            Err(rustix::io::Errno::EXIST) => {}
            Err(errno) => return Err(io::Error::from(errno).into()),
        }
    }
    let (temporary, fd) = created.ok_or(RecordError::Io(io::ErrorKind::AlreadyExists))?;
    let written = (|| -> io::Result<()> {
        if let Some(owner) = owner {
            fchown(&fd, Some(rustix::fs::Uid::from_raw(owner)), None)?;
        }
        fchmod(&fd, record_mode())?;
        let mut file = File::from(fd);
        file.write_all(bytes)?;
        file.sync_all()?;
        renameat(&handle, temporary.as_str(), &handle, RECORD_NAME)?;
        fsync(&handle)?;
        Ok(())
    })();
    if let Err(error) = written {
        // Ours and useless now (absent if the rename went through); the
        // write error is the one to report.
        let _ = unlinkat(&handle, temporary.as_str(), AtFlags::empty());
        return Err(error.into());
    }
    Ok(())
}

/// A regular file at `path` of at most [`MAX_RECORD_BYTES`], opened
/// without following a link and without blocking on a FIFO; a lock is
/// opened read-write, and created if absent only for [`Access::CreateLock`].
fn open_no_follow(path: &Path, access: Access) -> Result<File, RecordError> {
    use rustix::fs::{CWD, FileType, Mode, OFlags};
    let mut flags = OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC;
    flags |= match access {
        Access::Read => OFlags::RDONLY,
        Access::Lock => OFlags::RDWR,
        Access::CreateLock => OFlags::RDWR | OFlags::CREATE,
    };
    let fd = match rustix::fs::openat(CWD, path, flags, Mode::from_raw_mode(0o666)) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::LOOP | rustix::io::Errno::MLINK) => {
            return Err(RecordError::Corrupt);
        }
        Err(errno) => return Err(io::Error::from(errno).into()),
    };
    let stat = rustix::fs::fstat(&fd).map_err(io::Error::from)?;
    let regular = FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile;
    let small = u64::try_from(stat.st_size).is_ok_and(|size| size <= MAX_RECORD_BYTES);
    if !regular || !small {
        return Err(RecordError::Corrupt);
    }
    Ok(File::from(fd))
}

/// tmp + fsync + rename + fsync of the directory.
pub(crate) fn atomic_write(directory: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let temporary = directory.join(format!(".{name}.{}.tmp", std::process::id()));
    let destination = directory.join(name);
    {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    fs::rename(&temporary, &destination)?;
    File::open(directory)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{HostRecord, RecordError, RecordStore, Slot, State, parse_lsn};
    use uuid::Uuid;

    fn id(value: u128) -> Uuid {
        Uuid::from_u128(value)
    }

    pub(crate) fn active() -> HostRecord {
        HostRecord::bootstrap(id(1), id(2), id(3), &"ab".repeat(32))
    }

    #[test]
    fn a_record_round_trips_and_rejects_any_other_text() {
        let record = active();
        let bytes = record.encode();
        assert_eq!(HostRecord::decode(&bytes), Ok(record.clone()));
        let text = String::from_utf8(bytes).expect("utf8");
        for broken in [
            text.replace("MLHR1", "MLHR2"),
            text.replace("state=active", "state=pending"),
            text.replace("generation=1", "generation=01"),
            text.replace("slot=slot_a", "slot=slot_c"),
            format!("{text}extra=1\n"),
            text.trim_end().to_owned(),
            text.replace(&"ab".repeat(32), &"AB".repeat(32)),
        ] {
            assert_eq!(
                HostRecord::decode(broken.as_bytes()),
                Err(RecordError::Corrupt),
                "{broken}"
            );
        }
        let consuming_without_child = HostRecord {
            state: State::Consuming,
            assignment: Some(id(4)),
            operation: Some(id(5)),
            registered_lsn: Some("0/3000060".into()),
            ..record
        };
        assert!(!consuming_without_child.is_well_formed());
        assert_eq!(
            HostRecord::decode(&consuming_without_child.encode()),
            Err(RecordError::Corrupt)
        );
    }

    #[test]
    fn lsn_text_is_the_postgres_form() {
        assert_eq!(parse_lsn("0/3000060"), Some(0x0300_0060));
        assert_eq!(parse_lsn("1/0"), Some(1 << 32));
        for bad in [
            "",
            "0/",
            "/1",
            "0/3000060/1",
            "0/30000g0",
            "0/ab",
            "123456789/0",
        ] {
            assert_eq!(parse_lsn(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_lock_is_exclusive_and_replace_is_durable() {
        let directory = std::env::temp_dir().join(format!("host-record-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir(&directory).expect("dir");
        let store = RecordStore::new(&directory);
        assert_eq!(store.read(), Ok(None));
        let lock = store.lock().expect("lock");
        assert_eq!(store.lock().err(), Some(RecordError::Busy));
        lock.replace(&active()).expect("replace");
        let mut slot_b = active();
        slot_b.slot = Slot::B;
        slot_b.child_generation = Some(2);
        assert_eq!(lock.replace(&slot_b), Err(RecordError::Corrupt));
        assert_eq!(lock.read(), Ok(Some(active())));
        // A fork before exec can retain this open file description.
        let inherited = lock.file.try_clone().expect("duplicate");
        assert_eq!(store.lock().err(), Some(RecordError::Busy));
        drop(lock);
        let next = store.lock().expect("new owner");
        drop(inherited);
        assert_eq!(store.lock().err(), Some(RecordError::Busy));
        drop(next);
        assert!(store.lock().is_ok());
        let leftovers: Vec<_> = std::fs::read_dir(&directory)
            .expect("list")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        let _ = std::fs::remove_dir_all(&directory);
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "host-record-{name}-{}-{:x}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir(&directory).expect("dir");
        directory
    }

    /// Root never creates `host.lock` in the slot's directory: a root-owned
    /// lock would lock journal-init, running as the slot's account, out (F4).
    #[test]
    fn the_slot_owners_store_never_creates_the_lock() {
        let directory = scratch("absent-lock");
        // Stands for root: any process that is not the slot's account.
        let other = rustix::process::geteuid().as_raw().wrapping_add(1);
        let store = RecordStore::of_slot_owner(&directory, other);
        assert_eq!(
            store.lock().err(),
            Some(RecordError::Io(std::io::ErrorKind::NotFound))
        );
        assert!(
            !directory.join(super::LOCK_NAME).exists(),
            "nothing created"
        );
        drop(
            RecordStore::new(&directory)
                .lock()
                .expect("journal-init creates it"),
        );
        let own = rustix::process::geteuid().as_raw();
        assert!(RecordStore::of_slot_owner(&directory, own).lock().is_ok());
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// Root takes only a lock the slot's account owns: a lock file of any
    /// other owner is refused like one that is no regular file (B4).
    #[test]
    fn a_lock_of_another_owner_is_refused() {
        let directory = scratch("foreign-lock");
        drop(RecordStore::new(&directory).lock().expect("lock file"));
        let own = rustix::process::geteuid().as_raw();
        let foreign = RecordStore::of_slot_owner(&directory, own.wrapping_add(1));
        assert_eq!(foreign.lock().err(), Some(RecordError::Corrupt));
        let owned = RecordStore::of_slot_owner(&directory, own);
        assert!(owned.lock().is_ok());
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// A record root writes belongs to the slot's account with a fixed
    /// mode, and a temporary name pre-created by that account (the old
    /// `.host.record.<pid>.tmp`) does not block the replace (F4).
    #[test]
    fn a_record_written_for_the_slot_owner_is_theirs_and_unblockable() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        let directory = scratch("owner");
        let owner = std::fs::metadata(&directory).expect("dir").uid();
        drop(RecordStore::new(&directory).lock().expect("lock file"));
        let planted = directory.join(format!(".host.record.{}.tmp", std::process::id()));
        std::fs::write(&planted, "planted").expect("planted");
        let store = RecordStore::of_slot_owner(&directory, owner);
        let lock = store.lock().expect("lock");
        lock.replace(&active()).expect("replace");
        assert_eq!(lock.read(), Ok(Some(active())));
        let metadata =
            std::fs::symlink_metadata(directory.join(super::RECORD_NAME)).expect("record");
        assert!(metadata.is_file());
        assert_eq!(metadata.uid(), owner);
        assert_eq!(metadata.permissions().mode() & 0o7777, 0o644);
        assert_eq!(std::fs::read_to_string(&planted).expect("kept"), "planted");
        let temporaries = std::fs::read_dir(&directory)
            .expect("list")
            .filter_map(Result::ok)
            .filter(|entry| entry.path() != planted)
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(temporaries, 0);
        let _ = std::fs::remove_dir_all(&directory);
    }
}

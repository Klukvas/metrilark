//! The actor's fixed namespace `<root>/<dataset>/<operation>/<kind>.*`.
//! A slot is reserved once (`.reserve`); its body is a temporary file that is
//! fsynced, read back in full, then published without replace (`link`), and
//! only then the receipt (`.receipt`) is published the same way. A reserve
//! without a receipt is a partial slot forever: CLOSED, never rewritten.
use super::super::stream::{DigestState, Record, encode};
use super::super::types::{
    ArtifactKind, Binding, Closed, Cursor, MAX_BUFFER_BYTES, MAX_STORE_BYTES, PAGE_ROWS, Receipt,
};
use super::config::SinkConfig;
use sha2::{Digest as _, Sha256};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[path = "window_pin.rs"]
mod window_pin;

const RECEIPT_DOMAIN: &str = "metrilark-seed-sink-receipt-v1";

#[derive(Clone, Debug)]
pub struct SeedStore {
    root: PathBuf,
    min_free: u64,
    pub(super) ingestion_uid: u32,
}

/// The lock of [`SeedStore::hold`]; released when dropped.
#[derive(Debug)]
pub struct StoreHold(File);

impl Drop for StoreHold {
    fn drop(&mut self) {
        // Closing the descriptor releases the lock too; this only makes
        // the release independent of any duplicate of the descriptor.
        let _ = self.0.unlock();
    }
}

pub(super) enum Slot {
    New(Writer),
    /// Published before: the incoming stream must match it exactly.
    Existing(Receipt, DigestState),
}

fn kind_name(kind: ArtifactKind) -> &'static str {
    match kind {
        ArtifactKind::SeedSource => "seed_source",
        ArtifactKind::SeedInput => "seed_input",
        ArtifactKind::SeedOverlap => "seed_overlap",
        ArtifactKind::SeedGapActuals => "seed_gap_actuals",
        ArtifactKind::SeedVerification => "seed_verification",
    }
}

fn io_closed(error: &io::Error) -> Closed {
    if error.kind() == io::ErrorKind::StorageFull {
        Closed::Cap
    } else {
        Closed::Partial
    }
}

impl SeedStore {
    /// The root must be a real directory of `euid` with no group/other bits.
    pub fn open(config: &SinkConfig, euid: u32) -> Result<Self, Closed> {
        let metadata = fs::symlink_metadata(&config.root).map_err(|_| Closed::Session)?;
        if !metadata.is_dir() || metadata.uid() != euid || metadata.mode() & 0o077 != 0 {
            return Err(Closed::Session);
        }
        Ok(Self {
            root: config.root.clone(),
            min_free: config.min_free_bytes,
            ingestion_uid: config.producer_uid,
        })
    }

    /// An exclusive lock on the root for one recovery actor's whole life
    /// (review of the recovery channel, item 2). Each reservation is
    /// already exclusive (`.reserve` is created only once), but an
    /// orphaned actor could still write its open slot while a retried
    /// session starts a second actor here; the second refuses instead.
    pub fn hold(&self) -> Result<StoreHold, Closed> {
        use rustix::fs::{Mode, OFlags, open};
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let root = File::from(open(&self.root, flags, Mode::empty()).map_err(|_| Closed::Session)?);
        match root.try_lock() {
            Ok(()) => Ok(StoreHold(root)),
            Err(fs::TryLockError::WouldBlock) => Err(Closed::Conflict),
            Err(fs::TryLockError::Error(_)) => Err(Closed::Session),
        }
    }

    fn directory(&self, dataset: Uuid, operation: Uuid) -> PathBuf {
        self.root
            .join(dataset.hyphenated().to_string())
            .join(operation.hyphenated().to_string())
    }

    fn free_ok(&self, pending: u64) -> Result<(), Closed> {
        let stat = rustix::fs::statvfs(&self.root).map_err(|_| Closed::Cap)?;
        let free = u128::from(stat.f_bavail) * u128::from(stat.f_frsize);
        if free < u128::from(self.min_free) + u128::from(pending) {
            return Err(Closed::Cap);
        }
        Ok(())
    }

    /// Bytes of every published body under the root.
    fn used(&self) -> Result<u64, Closed> {
        let mut used = 0u64;
        for dataset in real_dirs(&self.root)? {
            for operation in real_dirs(&dataset)? {
                for entry in fs::read_dir(&operation).map_err(|_| Closed::Partial)? {
                    let entry = entry.map_err(|_| Closed::Partial)?;
                    let metadata = entry.metadata().map_err(|_| Closed::Partial)?;
                    if metadata.is_file() && entry.file_name().to_string_lossy().ends_with(".body")
                    {
                        used = used.checked_add(metadata.len()).ok_or(Closed::Cap)?;
                    }
                }
            }
        }
        Ok(used)
    }

    /// The published receipt of `(dataset, operation, kind)`; a reserve
    /// without one is partial.
    pub(super) fn find(
        &self,
        dataset: Uuid,
        operation: Uuid,
        kind: ArtifactKind,
    ) -> Result<Option<Receipt>, Closed> {
        let directory = self.directory(dataset, operation);
        let name = kind_name(kind);
        if matches!(
            kind,
            ArtifactKind::SeedVerification | ArtifactKind::SeedGapActuals
        ) {
            check_verification_slot(&directory, name)?;
        }
        match fs::read(directory.join(format!("{name}.receipt"))) {
            Ok(bytes) => {
                let receipt: Receipt =
                    serde_json::from_slice(&bytes).map_err(|_| Closed::Partial)?;
                let binding = &receipt.envelope.binding;
                let body = fs::symlink_metadata(directory.join(format!("{name}.body")))
                    .map_err(|_| Closed::Partial)?;
                if binding.kind != kind
                    || binding.operation_id != operation
                    || binding.target.dataset_id != dataset
                    || !body.is_file()
                    || body.len() != receipt.envelope.byte_count
                {
                    return Err(Closed::Partial);
                }
                Ok(Some(receipt))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                match fs::symlink_metadata(directory.join(format!("{name}.reserve"))) {
                    Ok(_) => Err(Closed::Partial),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                    Err(_) => Err(Closed::Partial),
                }
            }
            Err(_) => Err(Closed::Partial),
        }
    }

    /// Determine which control sockets the actor should open. This is
    /// scheduling only. The replay still needs full certified readback and
    /// an independent journal confirmation. Never fill just one of a pair.
    pub fn source_plan(&self, op: &super::super::Operation) -> Result<super::launch::Plan, Closed> {
        op.validate()?;
        let dataset = op.target.dataset_id;
        let id = op.operation_id;
        let present = |kind| {
            check_verification_slot(&self.directory(dataset, id), kind_name(kind))?;
            match self.find(dataset, id, kind)? {
                None => Ok(false),
                Some(r) if r.envelope.binding == op.binding(kind) => Ok(true),
                Some(_) => Err(Closed::Conflict),
            }
        };
        match (
            present(ArtifactKind::SeedSource)?,
            present(ArtifactKind::SeedOverlap)?,
        ) {
            (false, false) => Ok(super::launch::Plan::BeforeArchive),
            (true, true) => Ok(super::launch::Plan::ConfirmOnly),
            _ => Err(Closed::Partial),
        }
    }

    /// The gap producer can only reference two already published actor slots.
    pub(super) fn pinned_input(&self, binding: &Binding) -> Result<(Receipt, Record), Closed> {
        let dataset = binding.target.dataset_id;
        let op = binding.operation_id;
        check_verification_slot(&self.directory(dataset, op), kind_name(binding.kind))?;
        let receipt = self
            .find(dataset, op, binding.kind)?
            .ok_or(Closed::Partial)?;
        if receipt.envelope.binding != *binding {
            return Err(Closed::Conflict);
        }
        receipt.envelope.cursor.validate()?;
        self.check_body(&receipt)?;
        let line = self.open_body(&receipt)?.line()?.ok_or(Closed::Partial)?;
        let record = serde_json::from_slice(&line).map_err(|_| Closed::Partial)?;
        Ok((receipt, record))
    }

    /// Recheck the actual bytes, including whitespace, before a retry.
    pub(super) fn check_body(&self, receipt: &Receipt) -> Result<(), Closed> {
        let env = &receipt.envelope;
        let binding = &env.binding;
        let name = kind_name(binding.kind);
        let path = self
            .directory(binding.target.dataset_id, binding.operation_id)
            .join(format!("{name}.body"));
        let (bytes, rows, sha256) = read_back(&path)?;
        if (bytes, rows, sha256) != (env.byte_count, env.row_count, env.sha256)
            || receipt.receipt_id
                != crate::journal_readback::derived_uuid(
                    RECEIPT_DOMAIN,
                    &[
                        &binding.operation_id.to_string(),
                        name,
                        &crate::journal_readback::hex(&sha256),
                    ],
                )
        {
            return Err(Closed::Partial);
        }
        Ok(())
    }

    /// Reserves the slot once, or returns the published receipt to compare.
    pub(super) fn begin(&self, binding: &Binding) -> Result<Slot, Closed> {
        let (dataset, operation) = (binding.target.dataset_id, binding.operation_id);
        if let Some(receipt) = self.find(dataset, operation, binding.kind)? {
            return Ok(Slot::Existing(receipt, DigestState::default()));
        }
        self.free_ok(0)?;
        let used = self.used()?;
        if used >= MAX_STORE_BYTES {
            return Err(Closed::Cap);
        }
        let directory = self.directory(dataset, operation);
        private_dir(&directory)?;
        let name = kind_name(binding.kind);
        create_new(&directory.join(format!("{name}.reserve")), b"").map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                Closed::Partial
            } else {
                io_closed(&error)
            }
        })?;
        sync_dir(&directory)?;
        let temporary = directory.join(format!(".{name}.tmp"));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)
            .map_err(|_| Closed::Partial)?;
        Ok(Slot::New(Writer {
            store: self.clone(),
            binding: binding.clone(),
            directory,
            temporary,
            file,
            digest: DigestState::default(),
            used,
            written: 0,
            unchecked: 0,
        }))
    }

    pub(super) fn open_body(&self, receipt: &Receipt) -> Result<BodyReader, Closed> {
        let binding = &receipt.envelope.binding;
        let stored = self
            .find(
                binding.target.dataset_id,
                binding.operation_id,
                binding.kind,
            )?
            .ok_or(Closed::Partial)?;
        if stored != *receipt {
            return Err(Closed::Conflict);
        }
        let path = self
            .directory(binding.target.dataset_id, binding.operation_id)
            .join(format!("{}.body", kind_name(binding.kind)));
        let file = File::open(path).map_err(|_| Closed::Partial)?;
        Ok(BodyReader {
            receipt: stored,
            offset: 0,
            reader: BufReader::new(file),
            pending: None,
        })
    }
}

/// No receipt can legitimate a dangling reservation, foreign directory
/// or a substituted file. Check the receipt bound before allocating bytes.
fn check_verification_slot(directory: &Path, name: &str) -> Result<(), Closed> {
    let owner = rustix::process::geteuid().as_raw();
    for dir in [directory.parent().ok_or(Closed::Partial)?, directory] {
        match fs::symlink_metadata(dir) {
            Ok(m) if m.is_dir() && m.uid() == owner && m.mode() & 0o077 == 0 => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            _ => return Err(Closed::Partial),
        }
    }
    let mut reserved = false;
    for (suffix, limit) in [
        ("reserve", 0),
        ("body", super::super::MAX_FILE_BYTES),
        ("receipt", 8192),
    ] {
        match fs::symlink_metadata(directory.join(format!("{name}.{suffix}"))) {
            Ok(m)
                if m.is_file()
                    && m.nlink() == 1
                    && m.uid() == owner
                    && m.mode() & 0o077 == 0
                    && m.len() <= limit =>
            {
                if suffix == "reserve" {
                    reserved = true
                } else if !reserved {
                    return Err(Closed::Partial);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            _ => return Err(Closed::Partial),
        }
    }
    Ok(())
}

/// An open reservation: bytes go to the temporary file only.
pub(super) struct Writer {
    store: SeedStore,
    binding: Binding,
    directory: PathBuf,
    temporary: PathBuf,
    file: File,
    digest: DigestState,
    /// Published bytes of the whole store when the slot was reserved.
    used: u64,
    written: u64,
    /// Written since the last free-space check.
    unchecked: u64,
}

impl Writer {
    pub fn add(&mut self, record: &Record) -> Result<(), Closed> {
        // The digest refuses a file over MAX_FILE_BYTES before any write.
        self.digest.add(record)?;
        let bytes = encode(record)?;
        self.written += bytes.len() as u64;
        if self.used.saturating_add(self.written) > MAX_STORE_BYTES {
            return Err(Closed::Cap);
        }
        self.file.write_all(&bytes).map_err(|e| io_closed(&e))?;
        self.unchecked += bytes.len() as u64;
        if self.unchecked >= MAX_BUFFER_BYTES as u64 {
            self.unchecked = 0;
            self.store.free_ok(0)?;
        }
        Ok(())
    }

    /// fsync → full readback → no-replace body → directory fsync → receipt.
    pub fn publish(self, cursor: Cursor) -> Result<Receipt, Closed> {
        let envelope = self.digest.envelope(self.binding.clone(), cursor);
        self.file.sync_all().map_err(|e| io_closed(&e))?;
        drop(self.file);
        self.store.free_ok(0)?;
        // A paired capture reserves both slots at once. The first body may
        // now consume space which was free at the second reservation.
        if self.store.used()?.saturating_add(self.written) > MAX_STORE_BYTES {
            return Err(Closed::Cap);
        }
        let (bytes, rows, sha256) = read_back(&self.temporary)?;
        if (bytes, rows, sha256) != (envelope.byte_count, envelope.row_count, envelope.sha256) {
            return Err(Closed::Partial);
        }
        let name = kind_name(self.binding.kind);
        link_once(
            &self.temporary,
            &self.directory.join(format!("{name}.body")),
        )?;
        sync_dir(&self.directory)?;
        let receipt = Receipt {
            receipt_id: crate::journal_readback::derived_uuid(
                RECEIPT_DOMAIN,
                &[
                    &self.binding.operation_id.to_string(),
                    name,
                    &crate::journal_readback::hex(&envelope.sha256),
                ],
            ),
            envelope,
        };
        let mut text = serde_json::to_vec(&receipt).map_err(|_| Closed::Envelope)?;
        text.push(b'\n');
        let temporary = self.directory.join(format!(".{name}.receipt.tmp"));
        create_new(&temporary, &text).map_err(|e| io_closed(&e))?;
        link_once(&temporary, &self.directory.join(format!("{name}.receipt")))?;
        sync_dir(&self.directory)?;
        Ok(receipt)
    }

    /// The temporary body goes; the reservation stays (partial slot).
    pub fn abandon(self) {
        drop(self.file);
        // Best effort: a leftover temporary file never becomes a body.
        let _ = fs::remove_file(&self.temporary);
    }
}

/// Sequential pages of a published body; offsets are record numbers.
pub(super) struct BodyReader {
    pub receipt: Receipt,
    pub offset: u64,
    reader: BufReader<File>,
    pending: Option<Vec<u8>>,
}

impl BodyReader {
    fn line(&mut self) -> Result<Option<Vec<u8>>, Closed> {
        if let Some(line) = self.pending.take() {
            return Ok(Some(line));
        }
        let mut line = Vec::new();
        let read = (&mut self.reader)
            .take(MAX_BUFFER_BYTES as u64 + 1)
            .read_until(b'\n', &mut line)
            .map_err(|_| Closed::Partial)?;
        if read == 0 {
            return Ok(None);
        }
        if line.len() > MAX_BUFFER_BYTES {
            return Err(Closed::Cap);
        }
        if line.last() != Some(&b'\n') {
            return Err(Closed::Partial);
        }
        Ok(Some(line))
    }

    pub fn skip_to(&mut self, offset: u64) -> Result<(), Closed> {
        while self.offset < offset {
            self.line()?.ok_or(Closed::Partial)?;
            self.offset += 1;
        }
        Ok(())
    }

    /// Up to `PAGE_ROWS` records and `MAX_BUFFER_BYTES`; `true` at the end.
    pub fn page(&mut self) -> Result<(Vec<Record>, bool), Closed> {
        let (mut records, mut bytes) = (Vec::new(), 0usize);
        while records.len() < PAGE_ROWS as usize {
            let Some(line) = self.line()? else {
                if self.offset != self.receipt.envelope.row_count {
                    return Err(Closed::Partial);
                }
                return Ok((records, true));
            };
            if bytes + line.len() > MAX_BUFFER_BYTES {
                self.pending = Some(line);
                break;
            }
            bytes += line.len();
            records.push(serde_json::from_slice(&line).map_err(|_| Closed::Partial)?);
            self.offset += 1;
        }
        let complete = self.offset == self.receipt.envelope.row_count && self.peek_end()?;
        Ok((records, complete))
    }

    fn peek_end(&mut self) -> Result<bool, Closed> {
        if self.pending.is_some() {
            return Ok(false);
        }
        Ok(self
            .reader
            .fill_buf()
            .map_err(|_| Closed::Partial)?
            .is_empty())
    }
}

fn read_back(path: &Path) -> Result<(u64, u64, [u8; 32]), Closed> {
    let mut reader = BufReader::new(File::open(path).map_err(|_| Closed::Partial)?);
    let (mut digest, mut bytes, mut rows) = (Sha256::new(), 0u64, 0u64);
    loop {
        let chunk = reader.fill_buf().map_err(|_| Closed::Partial)?;
        if chunk.is_empty() {
            return Ok((bytes, rows, digest.finalize().into()));
        }
        digest.update(chunk);
        rows += chunk.iter().filter(|byte| **byte == b'\n').count() as u64;
        bytes += chunk.len() as u64;
        let used = chunk.len();
        reader.consume(used);
    }
}

fn real_dirs(path: &Path) -> Result<Vec<PathBuf>, Closed> {
    let mut found = Vec::new();
    for entry in fs::read_dir(path).map_err(|_| Closed::Partial)? {
        let entry = entry.map_err(|_| Closed::Partial)?;
        if entry.file_type().map_err(|_| Closed::Partial)?.is_dir() {
            found.push(entry.path());
        }
    }
    Ok(found)
}

/// `<dataset>/<operation>` under the root, 0700, never through a symlink.
fn private_dir(directory: &Path) -> Result<(), Closed> {
    let parent = directory.parent().ok_or(Closed::Partial)?;
    for path in [parent, directory] {
        match DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => sync_dir(path.parent().ok_or(Closed::Partial)?)?,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(io_closed(&error)),
        }
        let metadata = fs::symlink_metadata(path).map_err(|_| Closed::Partial)?;
        if !metadata.is_dir() || metadata.mode() & 0o077 != 0 {
            return Err(Closed::Partial);
        }
    }
    Ok(())
}

fn create_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Publication without replace: `link` fails if the name exists.
fn link_once(temporary: &Path, destination: &Path) -> Result<(), Closed> {
    fs::hard_link(temporary, destination).map_err(|error| {
        if error.kind() == io::ErrorKind::AlreadyExists {
            Closed::Conflict
        } else {
            io_closed(&error)
        }
    })?;
    fs::remove_file(temporary).map_err(|_| Closed::Partial)
}

fn sync_dir(path: &Path) -> Result<(), Closed> {
    File::open(path)
        .and_then(|directory| directory.sync_all())
        .map_err(|_| Closed::Partial)
}

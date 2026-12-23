//! Immutable first-generation journal body (ADR-0001 §4а). The promoted
//! candidate uses a different header and is never admitted on this path.
//! Inputs are independently observed by the caller. A file cannot supply
//! its own expected identity, manifest, or inventory.
use super::{
    adjudication::Position,
    aligned_hour,
    cut_rows::{self, Rows, Summary},
    valid_position,
};
use chrono::{DateTime, Datelike, Duration, Utc};
use metrilark_metering::restore_position::MAX_PROOF_BODY_BYTES;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::io::{self, BufReader, Read, Write};
use uuid::Uuid;

// Bound allocations before encoding. A partition has no variable-length
// names. The limit covers more than 170 days of attached hourly children.
pub(crate) const MAX_PARTITIONS: usize = 4096;
const MAX_HEADER: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Partition {
    pub oid: u32,
    pub lower: DateTime<Utc>,
    pub upper: DateTime<Utc>,
}

pub(crate) fn inventory(parts: &[Partition]) -> bool {
    if parts.is_empty() || parts.len() > MAX_PARTITIONS {
        return false;
    }
    let mut ids = std::collections::BTreeSet::new();
    parts.iter().all(|p| {
        p.oid != 0
            && ids.insert(p.oid)
            && (1..=9999).contains(&p.lower.year())
            && (1..=9999).contains(&p.upper.year())
            && aligned_hour(p.lower)
            && p.lower.checked_add_signed(Duration::hours(1)) == Some(p.upper)
    }) && parts.windows(2).all(|p| p[0].upper <= p[1].lower)
}

/// A still-active original writer at an exclusive, quiescent WAL cut.
/// No promotion or pending assignment is inferred from this data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    pub operation: Uuid,
    pub pause: Uuid,
    pub coverage: Uuid,
    pub dataset: Uuid,
    pub activation: Uuid,
    pub volume: Uuid,
    pub bootstrap_sha256: [u8; 32],
    pub source_sha256: [u8; 32],
    pub registrations_sha256: [u8; 32],
    pub system_identifier: u64,
    pub timeline: u32,
    pub flush_lsn: u64,
    pub certified: Position,
    pub closed_h: u64,
    pub partitions: Vec<Partition>,
}

#[derive(Serialize)]
struct Wire<'a> {
    version: u8,
    operation_id: Uuid,
    pause: Uuid,
    coverage_id: Uuid,
    dataset_id: Uuid,
    parent_activation_id: Uuid,
    epoch: u8,
    slot: &'static str,
    incarnation: Uuid,
    bootstrap_sha256: [u8; 32],
    source_sha256: [u8; 32],
    registrations_sha256: [u8; 32],
    system_identifier: String,
    timeline: u32,
    flush_lsn: String,
    certificate_kind: &'static str,
    certified_txid: String,
    certified_seq: String,
    closed_h: String,
    partitions: &'a [Partition],
}

fn refused() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid journal coverage")
}

impl Header {
    fn line(&self) -> io::Result<Vec<u8>> {
        if [
            self.operation,
            self.pause,
            self.coverage,
            self.dataset,
            self.activation,
            self.volume,
        ]
        .iter()
        .any(Uuid::is_nil)
            || self.bootstrap_sha256 == [0; 32]
            || self.source_sha256 == [0; 32]
            || self.registrations_sha256 == [0; 32]
            || self.system_identifier == 0
            || self.timeline == 0
            || self.flush_lsn == 0
            || !valid_position(self.certified, 1)
            || self.closed_h <= self.certified.txid
            || self.closed_h > i64::MAX as u64
            || !inventory(&self.partitions)
        {
            return Err(refused());
        }
        let mut bytes = serde_json::to_vec(&Wire {
            version: 2,
            operation_id: self.operation,
            pause: self.pause,
            coverage_id: self.coverage,
            dataset_id: self.dataset,
            parent_activation_id: self.activation,
            epoch: 1,
            slot: "slot_a",
            incarnation: self.volume,
            bootstrap_sha256: self.bootstrap_sha256,
            source_sha256: self.source_sha256,
            registrations_sha256: self.registrations_sha256,
            system_identifier: self.system_identifier.to_string(),
            timeline: self.timeline,
            flush_lsn: format!(
                "{:X}/{:X}",
                self.flush_lsn >> 32,
                self.flush_lsn & 0xffff_ffff
            ),
            certificate_kind: "monotone_processed",
            certified_txid: self.certified.txid.to_string(),
            certified_seq: self.certified.seq.to_string(),
            closed_h: self.closed_h.to_string(),
            partitions: &self.partitions,
        })?;
        bytes.push(b'\n');
        if bytes.len() > MAX_HEADER {
            return Err(refused());
        }
        Ok(bytes)
    }

    fn covers(&self, at: DateTime<Utc>) -> io::Result<()> {
        let i = self.partitions.partition_point(|p| p.upper <= at);
        if self.partitions.get(i).is_some_and(|p| p.lower <= at) {
            Ok(())
        } else {
            Err(refused())
        }
    }
}

/// Immutable expectations kept separately from the body. A summary of
/// just the row section cannot stand in for the whole-file digest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Manifest {
    bytes: u64,
    sha256: [u8; 32],
    pub(crate) suffix: Summary,
}

impl Manifest {
    pub fn bytes(self) -> u64 {
        self.bytes
    }
    pub fn rows(self) -> u64 {
        self.suffix.rows
    }
    pub fn sha256(self) -> [u8; 32] {
        self.sha256
    }
}

#[derive(Debug)]
struct HashWriter<W> {
    inner: W,
    hash: Sha256,
}

impl<W: Write> Write for HashWriter<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(data)?;
        self.hash.update(&data[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// A sizing pass uses io::sink(). The store repeats the pass into a
/// private temporary file and compares both manifests before publication.
#[derive(Debug)]
#[must_use]
pub struct Body<'a, W> {
    header: &'a Header,
    header_bytes: u64,
    rows: Rows<HashWriter<W>>,
}

impl Body<'_, Vec<u8>> {
    /// Transfer one bounded page while retaining the whole-stream hash.
    pub(crate) fn take_page(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.rows.output().inner)
    }
}

impl<'a, W: Write> Body<'a, W> {
    pub fn start(out: W, header: &'a Header) -> io::Result<Self> {
        let bytes = header.line()?;
        let header_bytes = bytes.len() as u64;
        let mut out = HashWriter {
            inner: out,
            hash: Sha256::new(),
        };
        out.write_all(&bytes)?;
        let rows = Rows::new(out, 1, header.certified, header_bytes)?;
        Ok(Self {
            header,
            header_bytes,
            rows,
        })
    }

    pub fn append(mut self, pos: Position, at: DateTime<Utc>) -> io::Result<Self> {
        self.header.covers(at)?;
        self.rows = self.rows.append(pos, at)?;
        Ok(self)
    }

    pub fn finish(self) -> io::Result<(W, Manifest)> {
        let (writer, suffix) = self.rows.finish()?;
        Ok((
            writer.inner,
            Manifest {
                bytes: self.header_bytes + suffix.bytes,
                sha256: writer.hash.finalize().into(),
                suffix,
            },
        ))
    }
}

/// A full readback. The trusted actor must separately authenticate the
/// header, expected manifest, authority over the file and physical cut.
#[derive(Debug)]
pub struct Readback<'a> {
    pub(crate) header: &'a Header,
    pub(crate) manifest: Manifest,
}

pub fn verify(
    mut input: impl Read,
    header: &Header,
    expected: Manifest,
) -> io::Result<Readback<'_>> {
    let line = header.line()?;
    let size = line.len() as u64;
    if expected.bytes > MAX_PROOF_BODY_BYTES
        || expected.suffix.bytes.checked_add(size) != Some(expected.bytes)
        || expected.suffix.rows > expected.suffix.bytes
    {
        return Err(refused());
    }
    let mut hash = Sha256::new();
    // Never allocate or deserialize a header using data from the file.
    let mut block = [0; 8192];
    for part in line.chunks(block.len()) {
        input.read_exact(&mut block[..part.len()])?;
        if &block[..part.len()] != part {
            return Err(refused());
        }
        hash.update(part);
    }
    cut_rows::verify_rows(
        BufReader::new(input),
        1,
        header.certified,
        size,
        expected.suffix,
        |at, bytes| {
            header.covers(at)?;
            hash.update(bytes);
            Ok(())
        },
    )?;
    if <[u8; 32]>::from(hash.finalize()) != expected.sha256 {
        return Err(refused());
    }
    Ok(Readback {
        header,
        manifest: expected,
    })
}

#[cfg(test)]
pub(crate) use tests::header as test_header;
#[cfg(test)]
mod tests;

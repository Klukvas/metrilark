//! Canonical NDJSON rows after the ADR-0001 cut header. This commitment
//! covers the suffix only. It cannot certify the header, file provenance,
//! partition inventory, or the physical cut on its own.
use super::{adjudication::Position, valid_position};
use chrono::{DateTime, Datelike, SecondsFormat, Timelike, Utc};
use metrilark_metering::restore_position::MAX_PROOF_BODY_BYTES;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::io::{self, BufRead, Read, Write};

// Two 19-digit decimals, a 27-byte timestamp, quotes, delimiters and LF.
const MAX_LINE: u64 = 76;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Summary {
    pub(super) rows: u64,
    pub(super) bytes: u64,
    sha256: [u8; 32],
}

fn refused() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid restore suffix")
}

/// A failed append consumes the stream. Never resume after a partial write.
#[must_use]
pub struct Rows<W> {
    out: W,
    epoch: i32,
    last: Position,
    hash: Sha256,
    limit: u64,
    bytes: u64,
    count: u64,
}

impl<W> std::fmt::Debug for Rows<W> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rows")
            .field("count", &self.count)
            .field("bytes", &self.bytes)
            .finish_non_exhaustive()
    }
}

impl<W: Write> Rows<W> {
    pub(super) fn output(&mut self) -> &mut W {
        &mut self.out
    }

    /// Pass zero for a sizing pass. For a file, charge the full header
    /// (including its line feed) against the same operation limit.
    pub fn new(out: W, epoch: i32, certified: Position, header_bytes: u64) -> io::Result<Self> {
        if !valid_position(certified, epoch) {
            return Err(refused());
        }
        Ok(Self {
            out,
            epoch,
            last: certified,
            hash: Sha256::new(),
            limit: MAX_PROOF_BODY_BYTES
                .checked_sub(header_bytes)
                .ok_or_else(refused)?,
            bytes: 0,
            count: 0,
        })
    }

    pub fn append(mut self, pos: Position, at: DateTime<Utc>) -> io::Result<Self> {
        if !valid_position(pos, self.epoch)
            || pos <= self.last
            || !(1..=9999).contains(&at.year())
            || at.nanosecond() >= 1_000_000_000
            || !at.nanosecond().is_multiple_of(1000)
        {
            return Err(refused());
        }
        let line = format!(
            "[\"{}\",\"{}\",\"{}\"]\n",
            pos.txid,
            pos.seq,
            at.to_rfc3339_opts(SecondsFormat::Micros, true)
        );
        let size = line.len() as u64;
        if size > MAX_LINE || size > self.limit - self.bytes {
            return Err(refused());
        }
        self.out.write_all(line.as_bytes())?;
        self.hash.update(line.as_bytes());
        self.bytes += size;
        self.count += 1;
        self.last = pos;
        Ok(self)
    }

    /// The caller still owns file and directory synchronization.
    pub fn finish(mut self) -> io::Result<(W, Summary)> {
        self.out.flush()?;
        Ok((
            self.out,
            Summary {
                rows: self.count,
                bytes: self.bytes,
                sha256: self.hash.finalize().into(),
            },
        ))
    }
}

/// Read from just after the independently verified header to exact EOF.
/// Bound even a missing delimiter before parsing. Hash both the bytes and
/// their canonical encoding so equivalent JSON cannot replace a row.
pub fn verify(
    input: impl BufRead,
    epoch: i32,
    certified: Position,
    header_bytes: u64,
    expected: Summary,
) -> io::Result<()> {
    verify_rows(input, epoch, certified, header_bytes, expected, |_, _| {
        Ok(())
    })
}

pub(super) fn verify_rows(
    mut input: impl BufRead,
    epoch: i32,
    certified: Position,
    header_bytes: u64,
    expected: Summary,
    mut observe: impl FnMut(DateTime<Utc>, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let mut rows = Rows::new(io::sink(), epoch, certified, header_bytes)?;
    let mut hash = Sha256::new();
    let mut line = Vec::with_capacity(MAX_LINE as usize);
    for _ in 0..expected.rows {
        line.clear();
        input.by_ref().take(MAX_LINE).read_until(b'\n', &mut line)?;
        if line.last() != Some(&b'\n') {
            return Err(refused());
        }
        let [txid, seq, at]: [&str; 3] = serde_json::from_slice(&line).map_err(|_| refused())?;
        let pos = Position {
            txid: txid.parse().map_err(|_| refused())?,
            seq: seq.parse().map_err(|_| refused())?,
        };
        let accepted_at = at.parse().map_err(|_| refused())?;
        rows = rows.append(pos, accepted_at)?;
        observe(accepted_at, &line)?;
        hash.update(&line);
    }
    if !input.fill_buf()?.is_empty()
        || rows.finish()?.1 != expected
        || <[u8; 32]>::from(hash.finalize()) != expected.sha256
    {
        return Err(refused());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    const C: Position = Position {
        txid: 150,
        seq: 150,
    };
    fn p(txid: u64) -> Position {
        Position { txid, seq: 17 }
    }
    fn at(us: i64) -> DateTime<Utc> {
        DateTime::from_timestamp_micros(us).unwrap()
    }

    #[test]
    fn exact_readback_with_reordered_times_and_no_payload() {
        let (body, expected) = Rows::new(Vec::new(), 1, C, 99)
            .unwrap()
            .append(p(201), at(2))
            .unwrap()
            .append(p(202), at(1))
            .unwrap()
            .finish()
            .unwrap();
        let text = String::from_utf8(body).unwrap();
        assert_eq!(
            text,
            "[\"201\",\"17\",\"1970-01-01T00:00:00.000002Z\"]\n[\"202\",\"17\",\"1970-01-01T00:00:00.000001Z\"]\n"
        );
        let check = |s: &str| verify(s.as_bytes(), 1, C, 99, expected);
        check(&text).unwrap();
        for bad in [
            text.trim_end().to_owned(),
            text.replace("201", "202"),
            text.replace("000002", "000003"),
            text.replace("201", "0201"),
            text.replace("Z", "+00:00"),
            format!("{text}\n"),
            "x".repeat(8192),
        ] {
            assert!(check(&bad).is_err());
        }
    }

    #[test]
    fn cap_includes_header_and_invalid_or_duplicate_rows_never_finish() {
        let rows = |n| Rows::new(Vec::new(), 1, C, n).unwrap();
        let (empty, summary) = rows(MAX_PROOF_BODY_BYTES).finish().unwrap();
        verify(empty.as_slice(), 1, C, MAX_PROOF_BODY_BYTES, summary).unwrap();
        assert!(rows(MAX_PROOF_BODY_BYTES).append(p(201), at(1)).is_err());
        assert!(rows(0).append(C, at(1)).is_err());
        assert!(
            rows(0)
                .append(p(201), at(1))
                .unwrap()
                .append(p(201), at(2))
                .is_err()
        );
        assert!(
            rows(0)
                .append(p(202), at(1))
                .unwrap()
                .append(p(201), at(2))
                .is_err()
        );
        assert!(
            rows(0)
                .append(p(201), DateTime::from_timestamp_nanos(1))
                .is_err()
        );
        assert!(rows(0).append(p(u64::MAX), at(1)).is_err());
        assert!(
            Rows::new(&mut [0u8; 5][..], 1, C, 0)
                .unwrap()
                .append(p(201), at(0))
                .is_err()
        );
    }
}

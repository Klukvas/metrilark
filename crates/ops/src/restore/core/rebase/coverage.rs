//! Bind the in-memory suffix to the exact post-promotion NDJSON proof
//! (ADR-0001 §4а). The approved receipt supplies the exclusive replay LSN.
//! No path from a request, unbounded line reads or second suffix vector.
use super::LedgerRebase;
use crate::fencing::evidence::Certificate;
use crate::restore::core::host_record::parse_lsn;
use chrono::{DateTime, SecondsFormat, Utc};
use ring::digest::{Context, SHA256};
use serde::Deserialize;
use std::io::{BufRead, Read};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    version: u8,
    operation_id: Uuid,
    dataset_id: Uuid,
    parent_activation_id: Uuid,
    coverage_id: Uuid,
    closed_h: String,
    certified_txid: String,
    certified_seq: String,
    replay_lsn: String,
}

struct Lines<R> {
    input: R,
    line: Vec<u8>,
    hash: Context,
    left: u64,
}

impl<R: BufRead> Lines<R> {
    fn next(&mut self) -> Option<&[u8]> {
        self.line.clear();
        // Header < 1 KiB, rows < 100 bytes. Bound even a missing LF.
        let mut reader = (&mut self.input).take(4096);
        let count = reader.read_until(b'\n', &mut self.line).ok()?;
        self.left = self.left.checked_sub(u64::try_from(count).ok()?)?;
        self.hash.update(&self.line);
        self.line.strip_suffix(b"\n")
    }
}

pub(super) fn check(
    request: &LedgerRebase,
    certificate: &Certificate,
    replay_lsn: u64,
    input: impl BufRead,
) -> Option<()> {
    let cut = request.cut.cut();
    if !certificate.within_cap()
        || replay_lsn == 0
        || u64::try_from(cut.suffix.len()).ok()? != certificate.coverage_rows
    {
        return None;
    }
    let mut lines = Lines {
        input,
        line: Vec::new(),
        hash: Context::new(&SHA256),
        left: certificate.coverage_bytes,
    };
    let first = lines.next()?;
    if !first.starts_with(b"{") {
        return None;
    }
    let header: Header = serde_json::from_slice(first).ok()?;
    if header.version != 1
        || header.operation_id != request.operation_id
        || header.dataset_id != cut.parent.dataset_id
        || header.parent_activation_id != cut.parent.activation_id
        || header.coverage_id != certificate.coverage_id
        || header.closed_h != *certificate.closed_h.as_ref()?
        || header.certified_txid != cut.certified.txid.to_string()
        || header.certified_seq != cut.certified.seq.to_string()
        || parse_lsn(&header.replay_lsn)? != replay_lsn
    {
        return None;
    }
    for expected in &cut.suffix {
        let [txid, seq, time]: [&str; 3] = serde_json::from_slice(lines.next()?).ok()?;
        let timestamp = DateTime::parse_from_rfc3339(time).ok()?.with_timezone(&Utc);
        if txid != expected.txid.to_string()
            || seq != expected.seq.to_string()
            || expected.seq <= 0
            || timestamp.to_rfc3339_opts(SecondsFormat::Micros, true) != time
        {
            return None;
        }
    }
    if lines.left != 0 || !lines.input.fill_buf().ok()?.is_empty() {
        return None;
    }
    let sha256 = lines.hash.finish();
    (sha256.as_ref() == certificate.coverage_sha256).then_some(())
}

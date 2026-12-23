//! First-generation capture while the original journal remains primary.
use super::{
    cursors::JournalReadError as Error,
    exposure::{self, ExposureSnapshot},
    live::{self, Recheck, Witness},
};
use crate::host::Node;
use crate::restore::core::{
    cut_file::{Body, Header, Manifest},
    host_record::parse_lsn,
};
use chrono::{DateTime, Utc};
use metrilark_ingestion::budget_sampler::seed::{Cursor, MAX_BUFFER_BYTES};
use metrilark_metering::restore_position::JournalPos;
use sqlx::PgPool;
use sqlx::Row;
use tokio::sync::mpsc;
use uuid::Uuid;

mod transfer;

const CLOSED: Error = Error("live_cut_unconfirmed");
type Tx = sqlx::Transaction<'static, sqlx::Postgres>;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Identity {
    pub system: u64,
    pub timeline: u32,
    pub started: DateTime<Utc>,
    pub database: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Image {
    pub identity: Identity,
    pub flush: u64,
    insert: u64,
}

pub(super) async fn image(tx: &mut Tx, readonly: bool) -> Result<Image, Error> {
    let row=sqlx::query("SELECT cs.system_identifier, ck.timeline_id::bigint, pg_catalog.pg_current_wal_flush_lsn()::text, pg_catalog.pg_current_wal_insert_lsn()::text, pg_catalog.pg_walfile_name(pg_catalog.pg_current_wal_flush_lsn()), pg_catalog.pg_postmaster_start_time(), d.oid::bigint FROM pg_catalog.pg_control_system() cs CROSS JOIN pg_catalog.pg_control_checkpoint() ck CROSS JOIN pg_catalog.pg_database d WHERE d.datname=pg_catalog.current_database() AND session_user='failover' AND current_user='failover' AND pg_catalog.current_setting('row_security')='off' AND pg_catalog.current_setting('transaction_isolation')='repeatable read' AND pg_catalog.current_setting('transaction_read_only')=$1 AND NOT pg_catalog.pg_is_in_recovery() AND NOT EXISTS (SELECT FROM pg_catalog.pg_stat_activity a WHERE a.datname=d.datname AND a.usename IN ('ingest_writer','worker_reader','ledger_journal','budget_sampler','journal_guard','journal_maint'))")
        .bind(if readonly { "on" } else { "off" })
        .fetch_optional(&mut **tx).await?.ok_or(CLOSED)?;
    let system = row.try_get::<i64, _>(0)? as u64;
    let timeline = u32::try_from(row.try_get::<i64, _>(1)?).map_err(|_| CLOSED)?;
    let flush = parse_lsn(row.try_get::<&str, _>(2)?).ok_or(CLOSED)?;
    let insert = parse_lsn(row.try_get::<&str, _>(3)?).ok_or(CLOSED)?;
    let segment = row.try_get::<&str, _>(4)?;
    if system == 0
        || timeline == 0
        || flush == 0
        || segment.len() != 24
        || !segment.starts_with(&format!("{timeline:08X}"))
    {
        return Err(CLOSED);
    }
    Ok(Image {
        identity: Identity {
            system,
            timeline,
            started: row.try_get(5)?,
            database: row.try_get(6)?,
        },
        flush,
        insert,
    })
}

/// Taking the original SHARE locks can itself append WAL. Wait for a
/// flushed, writer-free start before accepting the source snapshot.
/// Never move the expected LSN after accepting it.
async fn start(source: &Source<'_>) -> Result<(Tx, Image), Error> {
    let journal = source.journal;
    if journal.options().get_max_connections() < 2 {
        return Err(CLOSED);
    }
    for attempt in 0..40 {
        let mut tx = exposure::readonly(journal).await?;
        let first = image(&mut tx, true).await?;
        if first.insert == first.flush {
            return Ok((tx, first));
        }
        tx.rollback().await?;
        if attempt == 0 {
            // A commit can end exactly at a WAL page boundary while
            // the next insert pointer already skips its header. Do
            // one more compatible lock/readback before taking the cut.
            // Never infer that a particular byte gap is safe to ignore.
            live::compare_current(journal, source.cursor, source.witness, source.snapshot).await?;
            continue;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    Err(CLOSED)
}

/// The caller retains the maintenance, mirror and worker guards. Neither
/// the physical cut nor its identity is supplied by the operator.
pub(crate) struct Source<'a> {
    pub registrations_sha256: [u8; 32],
    pub operation: Uuid,
    pub pause: Uuid,
    pub cursor: Cursor,
    pub node: &'a Node,
    pub journal: &'a PgPool,
    pub witness: &'a Witness,
    pub snapshot: &'a ExposureSnapshot,
    pub check: &'a Recheck,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Capture,
    Reopen,
}

impl Source<'_> {
    async fn compare(&self, tx: &mut Tx, expected: &Image) -> Result<(), Error> {
        if expected.identity != self.witness.identity
            || image(tx, true).await? != *expected
            || live::partitions(tx).await? != self.witness.partitions
            || exposure::read_in(tx, self.cursor.origin).await? != *self.snapshot
            || image(tx, true).await? != *expected
        {
            return Err(CLOSED);
        }
        self.check.confirm().await
    }

    fn header(&self, image: &Image, mode: Mode) -> Result<Header, Error> {
        let (coverage, flush_lsn) = match mode {
            Mode::Capture => (Uuid::new_v4(), image.flush),
            Mode::Reopen => {
                crate::host::cut_store::hint(self.node, self.operation).map_err(|_| CLOSED)?
            }
        };
        if flush_lsn > image.flush {
            return Err(CLOSED);
        }
        let record = self.node.record().map_err(|_| CLOSED)?.ok_or(CLOSED)?;
        let text = record.receipt_sha256;
        if text.len() != 64 || !text.is_ascii() {
            return Err(CLOSED);
        }
        let mut bootstrap_sha256 = [0; 32];
        for (i, pair) in text.as_bytes().as_chunks::<2>().0.iter().enumerate() {
            let digits = std::str::from_utf8(pair).map_err(|_| CLOSED)?;
            bootstrap_sha256[i] = u8::from_str_radix(digits, 16).map_err(|_| CLOSED)?;
        }
        Ok(Header {
            operation: self.operation,
            pause: self.pause,
            coverage,
            dataset: self.cursor.origin.dataset_id,
            activation: self.cursor.origin.activation_id,
            volume: self.witness.volume,
            bootstrap_sha256,
            source_sha256: self.witness.source_digest()?,
            registrations_sha256: self.registrations_sha256,
            system_identifier: image.identity.system,
            timeline: image.identity.timeline,
            flush_lsn,
            certified: self.snapshot.highwater.covered_cut.ok_or(CLOSED)?,
            closed_h: self.witness.closed_h.parse().map_err(|_| CLOSED)?,
            partitions: self.witness.partitions.clone(),
        })
    }

    /// The sizing and writing passes see exactly the same MVCC snapshot.
    /// The file reader gets EOF only after a separate snapshot and a final
    /// check of the actual WAL frontier agree. Cancellation sends no EOF.
    pub async fn read(&self, mode: Mode) -> Result<(Header, Manifest, Vec<JournalPos>), Error> {
        // The uncommitted SHARE lock may leave a partial WAL block that
        // the background writer need not flush. A second matching SHARE
        // transaction commits while the first stays held. Still require
        // the actual flush and insert frontiers to agree afterwards.
        live::compare_current(self.journal, self.cursor, self.witness, self.snapshot).await?;
        let (mut tx, first) = start(self).await?;
        self.compare(&mut tx, &first).await?;
        let header = self.header(&first, mode)?;
        let mut positions = position_buffer(self.snapshot.suffix.count)?;
        let expected = scan(&mut tx, &header, self.snapshot, Some(&mut positions), None).await?;
        if expected.suffix != self.witness.suffix_times {
            return Err(CLOSED);
        }
        if mode == Mode::Reopen {
            // Never send a replay through publish, even if an object
            // disappears while the independent measurement is running.
            if image(&mut tx, true).await? != first {
                return Err(CLOSED);
            }
            tx.commit().await?;
            self.finish(&first).await?;
            return Ok((header, expected, positions));
        }
        let (send, reader) = transfer::pipe();
        let node = self.node.clone();
        let target = header.clone();
        let worker = tokio::task::spawn_blocking(move || {
            crate::host::cut_store::publish(&node, &target, expected, reader)
                .map(|stored| stored.manifest())
                .map_err(|_| CLOSED)
        });
        let result = async {
            let actual = scan(&mut tx, &header, self.snapshot, None, Some(&send)).await?;
            if actual != expected || image(&mut tx, true).await? != first {
                return Err(CLOSED);
            }
            tx.commit().await?;
            self.finish(&first).await?;
            send.send(None).await.map_err(|_| CLOSED)
        }
        .await;
        drop(send);
        let saved = worker.await.map_err(|_| CLOSED)?;
        result?;
        if saved? != expected {
            return Err(CLOSED);
        }
        Ok((header, expected, positions))
    }

    async fn finish(&self, first: &Image) -> Result<(), Error> {
        let mut fresh = exposure::readonly(self.journal).await?;
        self.compare(&mut fresh, first).await?;
        fresh.commit().await?;
        self.check.confirm().await
    }
}

// VerifiedCut currently needs a complete Vec. Charge it before allocating
// and leave headroom for the SQL page, file header and transfer buffers.
fn position_buffer(count: u64) -> Result<Vec<JournalPos>, Error> {
    let count = usize::try_from(count).map_err(|_| CLOSED)?;
    if count > MAX_BUFFER_BYTES / 4 / size_of::<JournalPos>() {
        return Err(Error("live_cut_position_buffer_full"));
    }
    let mut buffer = Vec::new();
    buffer.try_reserve_exact(count).map_err(|_| CLOSED)?;
    Ok(buffer)
}

async fn scan(
    tx: &mut Tx,
    header: &Header,
    snapshot: &ExposureSnapshot,
    mut positions: Option<&mut Vec<JournalPos>>,
    out: Option<&mpsc::Sender<Option<Vec<u8>>>>,
) -> Result<Manifest, Error> {
    let mut body = Body::start(Vec::new(), header).map_err(|_| CLOSED)?;
    let mut left = snapshot.suffix.count;
    let mut last = JournalPos::new(header.certified.txid, header.certified.seq);
    if let Some(out) = out {
        out.send(Some(body.take_page())).await.map_err(|_| CLOSED)?;
    } else {
        drop(body.take_page());
    }
    while left != 0 {
        for (point, at) in live::page(tx, last).await? {
            left = left.checked_sub(1).ok_or(CLOSED)?;
            body = body.append(point, at).map_err(|_| CLOSED)?;
            last = JournalPos::new(point.txid, point.seq);
            if let Some(v) = positions.as_mut() {
                v.push(last);
            }
        }
        let page = body.take_page();
        if let Some(out) = out {
            out.send(Some(page)).await.map_err(|_| CLOSED)?;
        }
    }
    if snapshot.frozen_cut.position.map(|p| (p.txid, p.seq)) != Some((last.txid, last.seq)) {
        return Err(CLOSED);
    }
    let (_, m) = body.finish().map_err(|_| CLOSED)?;
    Ok(m)
}

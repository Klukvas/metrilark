//! The pre-archive source is signed off by two independent service peers.
//! Only the actor grants a session the right to publish the worker header.
//! A normal journal session may still replay it, but cannot create it.
use super::super::{
    ArtifactKind, Binding, Closed, Cursor, HeldSource, Operation, Position, Record,
    SeedControlPlane, SeedProducer,
};
use super::{
    ActorSink, SeedStore, server,
    store::Slot,
    verification::Producers,
    wire::{read_frame, write_frame},
};
use metrilark_metering::restore_capture::{RecoverySeal, recovery_seal};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use sqlx::postgres::PgConnectOptions;
use std::future::Future;
use tokio::{
    io::{AsyncWriteExt, BufReader},
    net::UnixStream,
};

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Frame {
    operation: Operation,
    seal: RecoverySeal,
}

pub(crate) fn validate(op: &Operation, seal: &RecoverySeal) -> Result<(), Closed> {
    op.source_mode()?;
    let c = op.source.cp_cursor;
    let (txid, seq) = seal.certificate_cursor;
    Cursor {
        origin: c.origin,
        position: Some(Position { txid, seq }),
    }
    .validate()?;
    if c.position.map(|p| (p.txid, p.seq)) != Some(seal.cursor)
        || (c.origin.dataset_id, c.origin.activation_id, c.origin.epoch)
            != (seal.dataset_id, seal.activation_id, seal.epoch)
        || op.source.ordinary_certificate_id != seal.certificate_id
        || seal.certificate_sha256 == [0; 32]
        || seal.snapshot_sha256 == [0; 32]
        || seal.certificate_cursor > seal.cursor
        || seal.continuity_id.is_nil()
        || seal.ordinary_until != op.scope.from_hour
        || seal.ordinary_until > seal.floor_p
        || metrilark_metering::ordinary_until_for_processed(seal.processed_until)
            != seal.ordinary_until
        || metrilark_metering::ordinary_until_for_processed(seal.sealed_until) != seal.sealed_until
        || !metrilark_metering::ordinary_bound_supported(
            seal.ordinary_until,
            Some(seal.sealed_until),
        )
    {
        return Err(Closed::Provenance);
    }
    Ok(())
}

/// Worker process. Its credentials never cross either socket.
pub async fn send_worker(
    mut socket: UnixStream,
    pool: &PgPool,
    op: &Operation,
) -> Result<(), Closed> {
    op.source_mode()?;
    let seal = recovery_seal(pool)
        .await
        .map_err(|_| Closed::CpUnavailable)?;
    validate(op, &seal)?;
    write_frame(
        &mut socket,
        &Frame {
            operation: op.clone(),
            seal,
        },
    )
    .await?;
    socket.shutdown().await.map_err(|_| Closed::Session)
}

async fn frame(reader: &mut BufReader<UnixStream>, op: &Operation) -> Result<Frame, Closed> {
    let f: Frame = read_frame(reader, 16384).await?.ok_or(Closed::Partial)?;
    if f.operation != *op {
        return Err(Closed::Conflict);
    }
    validate(op, &f.seal)?;
    Ok(f)
}

/// Journal process. The header arrives before Hello. The actor verifies
/// the exact echo against what the separately authenticated worker sent.
pub async fn send_journal<C: SeedControlPlane>(
    stream: UnixStream,
    options: &PgConnectOptions,
    cp: C,
    op: &Operation,
) -> Result<HeldSource, Closed> {
    let mut reader = BufReader::new(stream);
    let f = frame(&mut reader, op).await?;
    if !reader.buffer().is_empty() {
        return Err(Closed::Session);
    }
    let sink = ActorSink::connect(reader.into_inner(), None, op.operation_id, op.target).await?;
    let mut producer = SeedProducer::connect(options, cp, sink).await?;
    let held = producer.capture_new(op, Some(Box::new(f.seal))).await?;
    producer.sink.finish().await?;
    Ok(held)
}

pub(super) struct Reserved {
    pub(super) slot: Option<Slot>,
    pub(super) overlap: Option<Slot>,
    pub(super) op: Operation,
    pub(super) seal: RecoverySeal,
}

impl Reserved {
    pub(super) fn take(&mut self, b: &Binding) -> Result<Slot, Closed> {
        if self.op.binding(b.kind) != *b {
            return Err(Closed::Conflict);
        }
        match b.kind {
            ArtifactKind::SeedSource => self.slot.take(),
            ArtifactKind::SeedOverlap if self.slot.is_none() => self.overlap.take(),
            _ => None,
        }
        .ok_or(Closed::Provenance)
    }
}

/// A normal Put cannot smuggle a worker header through another kind.
pub(super) fn check_record(
    grant: Option<&Reserved>,
    b: &Binding,
    r: &Record,
    first: bool,
) -> Result<(), Closed> {
    match (grant, b.kind, r) {
        (
            Some(grant),
            ArtifactKind::SeedSource,
            Record::Source {
                operation,
                ordinary: Some(seal),
                cursor,
                true_hourly: true,
                snapshot,
            },
        ) if first
            && *operation == grant.op
            && **seal == grant.seal
            && !snapshot.is_empty()
            && cursor.origin == operation.source.cp_cursor.origin
            && cursor.origin.epoch == 1
            && cursor.position <= operation.source.frozen_cut.position =>
        {
            cursor.validate()
        }
        (Some(_), ArtifactKind::SeedSource, Record::Quota { .. }) if !first => Ok(()),
        (
            _,
            _,
            Record::Source {
                ordinary: Some(_), ..
            },
        )
        | (Some(_), ArtifactKind::SeedSource, _) => Err(Closed::Provenance),
        _ => Ok(()),
    }
}

impl SeedStore {
    /// A retry reads the first capture without calling launch. An incomplete
    /// reservation never authorizes querying a changed control plane.
    pub async fn capture_certified<F>(
        &self,
        op: &Operation,
        launch: impl FnOnce() -> F,
    ) -> Result<(HeldSource, RecoverySeal), Closed>
    where
        F: Future<Output = Result<Producers, Closed>>,
    {
        op.source_mode()?;
        let b = op.binding(ArtifactKind::SeedSource);
        if let slot @ Slot::New(_) = self.begin(&b)? {
            // Reserve both before either child starts. Otherwise a generic
            // session could fill a missing overlap after the journal died.
            let overlap @ Slot::New(_) = self.begin(&op.binding(ArtifactKind::SeedOverlap))? else {
                return Err(Closed::Conflict);
            };
            tokio::time::timeout(server::SESSION_LIMIT, async {
                let peers = launch().await?;
                let expected = peers.journal.0;
                let (worker, mut journal) = self.authenticate(&b, peers)?;
                let mut reader = BufReader::new(worker);
                let header = frame(&mut reader, op).await?;
                if read_frame::<_, Frame>(&mut reader, 16384).await?.is_some() {
                    return Err(Closed::Envelope);
                }
                write_frame(&mut journal, &header).await?;
                let (read, mut write) = journal.into_split();
                let reserved = Reserved {
                    slot: Some(slot),
                    overlap: Some(overlap),
                    op: op.clone(),
                    seal: header.seal,
                };
                server::exchange(
                    read,
                    &mut write,
                    Some(expected),
                    expected.producer_uid,
                    self,
                    None,
                    Some(reserved),
                )
                .await
            })
            .await
            .map_err(|_| Closed::Session)??;
        }
        self.read_certified(op)
    }

    /// A replay-only probe must never allocate either of the source slots.
    pub fn read_certified(&self, op: &Operation) -> Result<(HeldSource, RecoverySeal), Closed> {
        op.source_mode()?;
        let (source, head) = self.pinned_input(&op.binding(ArtifactKind::SeedSource))?;
        let Record::Source {
            operation,
            ordinary: Some(seal),
            cursor,
            true_hourly: true,
            snapshot,
        } = head
        else {
            return Err(Closed::Provenance);
        };
        if operation != *op
            || cursor != source.envelope.cursor
            || cursor.origin != op.source.cp_cursor.origin
            || cursor.origin.epoch != 1
            || cursor.position > op.source.frozen_cut.position
            || snapshot.is_empty()
        {
            return Err(Closed::Conflict);
        }
        validate(op, &seal)?;
        let (overlap, head) = self.pinned_input(&op.binding(ArtifactKind::SeedOverlap))?;
        if overlap.envelope.cursor != cursor
            || !matches!(head, Record::Overlap{operation,source:held,snapshot:s} if operation==*op && held==source && s==snapshot)
        {
            return Err(Closed::Conflict);
        }
        Ok((HeldSource { source, overlap }, *seal))
    }
}

//! Step 9 uses an immutable pre-archive decision, then one worker snapshot
//! of the possibly archive-augmented ledger. Only the actor opens bodies.
//! A new snapshot is never requested during application or retry.
use super::gap::{self, GapError, GapKey, GapProof, GapSink, HeldCursor, Receipt};
use crate::restore::core::{
    adjudication::{Adjudicated, AncestryEdge, Position, adjudicate},
    ordinary::{
        ActualRow, ActualsKind, CertificateSource, ConsumerActuals, OrdinaryCertificate,
        ordinary_lower_bound, seed_gap_actuals,
    },
};
use crate::restore::journal::exposure::ExposureSnapshot;
use chrono::{DateTime, Duration, Utc};
use metrilark_ingestion::budget_sampler::seed::{
    self, ArtifactKind, Closed, Operation,
    sink_actor::{
        Expected, SeedStore,
        gap::{self as wire, Header, JournalInput, Prearchive, ReceiptRef},
        verification::HourKey,
    },
};
use metrilark_metering::{
    CoveredEvidence, HourlyEvidence, HourlyEvidenceRequest, HourlyRow, OrganizationScope,
    OriginIdentity, SourceCut, bill_class_text, env_kind_text,
    restore_capture::{self, RecoverySeal},
    source_class_text,
};
#[path = "held_checkpoint.rs"]
mod checkpoint;
pub(crate) use checkpoint::HeldWindow;
#[path = "held_corrections.rs"]
mod corrections;
#[path = "held_hours.rs"]
mod hours;
pub use corrections::Amendments;
pub(crate) use corrections::CorrectionPin;
pub(crate) use hours::{original_hours, project_hours};
use sqlx::PgPool;
use std::collections::BTreeMap;
use std::future::Future;
use tokio::net::UnixStream;
use uuid::Uuid;

fn request(h: &Header) -> HourlyEvidenceRequest {
    let b = &h.binding;
    HourlyEvidenceRequest {
        operation_id: b.operation_id,
        dataset_id: h.cut.origin.dataset_id,
        activation_id: h.cut.origin.activation_id,
        epoch: h.cut.origin.epoch,
        from_hour: b.scope.from_hour,
        to_hour: b.scope.to_hour,
        organization_scope: match b.scope.organization {
            seed::OrganizationScope::All => OrganizationScope::All,
            seed::OrganizationScope::One(id) => OrganizationScope::One(id),
        },
    }
}

fn seal_cut(seal: &RecoverySeal) -> seed::Cursor {
    seed::Cursor {
        origin: seed::Origin {
            dataset_id: seal.dataset_id,
            activation_id: seal.activation_id,
            epoch: seal.epoch,
        },
        position: Some(seed::Position {
            txid: seal.cursor.0,
            seq: seal.cursor.1,
        }),
    }
}

/// A worker receives the pre-archive decision rather than a free-standing
/// cursor. Its hash is the actor's independently pinned exposure receipt.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerRequest {
    pub header: Header,
    pub original: Prearchive,
}

/// Run under the ledger_writer service identity, with its own local pool.
/// No frames are sent if the certificate or position changed since capture.
pub async fn send_worker(
    stream: UnixStream,
    pool: &PgPool,
    challenge: WorkerRequest,
) -> Result<(), Closed> {
    let WorkerRequest {
        header: h,
        original,
    } = challenge;
    let held = &original.seal;
    if original.pin()? != h.exposure
        || original.operation.binding(ArtifactKind::SeedGapActuals) != h.binding
        || ReceiptRef::from(&original.source) != h.source
        || ReceiptRef::from(&original.overlap) != h.overlap
        || h.cut != seal_cut(held)
        || h.certificate_id != held.certificate_id
        || h.certificate_sha256 != held.certificate_sha256
    {
        return Err(Closed::Provenance);
    }
    let cp = restore_capture::capture_gap(pool, &request(&h), held)
        .await
        .map_err(|_| Closed::CpUnavailable)?;
    if cp.sealed_until != held.sealed_until && h.archive.is_none() {
        return Err(Closed::Provenance);
    }
    let rows = cp.rows.into_iter().map(|(k, n)| wire::Row {
        key: HourKey {
            organization: k.organization,
            project: k.project,
            environment: k.environment,
            source: k.source,
            hour: k.hour,
        },
        open: n.open,
        sealed: n.sealed,
        late: n.late,
        correction: n.correction,
    });
    wire::send(stream, h, cp.snapshot, rows).await
}

pub(crate) fn ordinary(seal: &RecoverySeal) -> OrdinaryCertificate {
    OrdinaryCertificate {
        certificate_id: seal.certificate_id,
        source: CertificateSource::NormalProducer,
        acquired_before_restore: true,
        origin: OriginIdentity {
            dataset_id: seal.dataset_id,
            activation_id: seal.activation_id,
            epoch: seal.epoch,
        },
        cursor: Position {
            txid: seal.certificate_cursor.0,
            seq: seal.certificate_cursor.1,
        },
        processed_until: seal.processed_until,
        sealed_until: Some(seal.sealed_until),
        ordinary_until: seal.ordinary_until,
        floor_p: seal.floor_p,
        continuity_id: seal.continuity_id,
    }
}

/// Preconditions for a real gap. An empty journal, an already replayable
/// cursor and a folded-only source require separate restore paths.
#[derive(Debug)]
pub struct BeforeArchive {
    record: Prearchive,
    op: Operation,
    decision: Adjudicated,
    h0: DateTime<Utc>,
    positions: [u8; 32],
    header: Header,
}

impl BeforeArchive {
    pub fn check(
        op: &Operation,
        seal: &RecoverySeal,
        journal: &ExposureSnapshot,
        edges: &[AncestryEdge],
        held: &seed::HeldSource,
        exposure_id: Uuid,
    ) -> Result<Self, Closed> {
        op.validate()?;
        journal
            .check_operation(op)
            .map_err(|_| Closed::Provenance)?;
        let h0 = journal.h0_hour.ok_or(Closed::Coverage)?;
        let positions = journal.h0_positions.ok_or(Closed::Coverage)?;
        if seal_cut(seal) != op.source.cp_cursor
            || seal.certificate_id != op.source.ordinary_certificate_id
            || seal.certificate_cursor > seal.cursor
            || seal.snapshot_sha256 == [0; 32]
            || seal.certificate_sha256 == [0; 32]
            || op.source.cp_cursor.position >= journal.oldest
            || op.scope.from_hour != seal.ordinary_until
            || h0.checked_add_signed(Duration::hours(1)) != Some(op.scope.to_hour)
            || exposure_id.is_nil()
            || held.source.envelope.binding != op.binding(ArtifactKind::SeedSource)
            || held.overlap.envelope.binding != op.binding(ArtifactKind::SeedOverlap)
            || held.source.envelope.cursor != held.overlap.envelope.cursor
            || held.source.envelope.cursor.origin != op.source.cp_cursor.origin
        {
            return Err(Closed::Provenance);
        }
        let cert = ordinary(seal);
        let bound = ordinary_lower_bound(Some(&cert), &[]).map_err(|_| Closed::Coverage)?;
        let decision = adjudicate(
            Some(&journal.highwater),
            &cert,
            bound,
            &journal.suffix,
            edges,
        )
        .map_err(|_| Closed::Coverage)?;
        let highwater = decision
            .covered_cut
            .map(checkpoint::wire)
            .ok_or(Closed::Coverage)?;
        let oldest = journal.oldest.ok_or(Closed::Coverage)?;
        let suffix_cut = decision.suffix_cut.map(checkpoint::wire);
        if oldest > suffix_cut.unwrap_or(highwater)
            || op.source.frozen_cut.position != Some(suffix_cut.unwrap_or(highwater))
            || held.source.envelope.cursor.position > op.source.frozen_cut.position
            || edges
                .iter()
                .any(|e| e.kind != crate::restore::core::adjudication::EdgeKind::SameBranch)
        {
            return Err(Closed::Provenance);
        }
        let record = Prearchive {
            version: 1,
            live_window: op.live_window_reference(held.source.envelope.cursor)?,
            operation: op.clone(),
            source: held.source.clone(),
            overlap: held.overlap.clone(),
            exposure_id,
            seal: seal.clone(),
            highwater,
            floor: decision.floor_p,
            oldest,
            h0,
            positions,
            suffix_count: decision.suffix_count,
            suffix_cut,
            suffix_min: decision.suffix_min,
            decision: decision.sha256,
        };
        let header = Header {
            binding: op.binding(ArtifactKind::SeedGapActuals),
            cut: op.source.cp_cursor,
            certificate_id: seal.certificate_id,
            certificate_sha256: seal.certificate_sha256,
            source: ReceiptRef::from(&held.source),
            overlap: ReceiptRef::from(&held.overlap),
            exposure: record.pin()?,
            archive: None,
        };
        Ok(Self {
            record,
            op: op.clone(),
            decision,
            h0,
            positions,
            header,
        })
    }
    pub fn pin(&self) -> ReceiptRef {
        self.header.exposure
    }

    pub fn after_archive(
        self,
        store: &SeedStore,
        expected: ReceiptRef,
        archive: Option<ReceiptRef>,
    ) -> Result<GapPass, Closed> {
        if self.pin() != expected
            || store.read_prearchive(self.op.operation_id, self.op.target, expected)? != self.record
        {
            return Err(Closed::Conflict);
        }
        Ok(GapPass {
            original: self.record,
            header: Header {
                archive,
                ..self.header
            },
            op: self.op,
            decision: self.decision,
            h0: self.h0,
            positions: self.positions,
        })
    }
}

#[derive(Debug)]
pub struct GapPass {
    original: Prearchive,
    header: Header,
    op: Operation,
    decision: Adjudicated,
    h0: DateTime<Utc>,
    positions: [u8; 32],
}

/// A checked batch cannot be edited between comparing the existing
/// helper events and replaying exactly the frozen source.
pub(crate) struct PreparedGap {
    decision: Adjudicated,
    proof: GapProof,
    rows: Vec<gap::GapCorrection>,
}

impl PreparedGap {
    pub(crate) fn rows(&self) -> &[gap::GapCorrection] {
        &self.rows
    }

    pub(crate) async fn dispatch(&self, sink: &mut impl GapSink) -> Result<Vec<Uuid>, GapError> {
        gap::apply_adjudicated(sink, &self.proof, &self.rows, &self.decision).await
    }
}

impl GapPass {
    pub fn worker_request(&self) -> WorkerRequest {
        WorkerRequest {
            header: self.header.clone(),
            original: self.original.clone(),
        }
    }

    fn journal(&self, store: &SeedStore) -> Result<JournalInput, Closed> {
        let saved =
            store.read_prearchive(self.op.operation_id, self.op.target, self.header.exposure)?;
        if saved.operation != self.op || saved.decision != self.decision.sha256 {
            return Err(Closed::Conflict);
        }
        let input = store.gap_journal(&self.header)?;
        if input.seal != saved.seal
            || input.operation != self.op
            || input.positions != self.positions
            || input.retained.keys().any(|k| k.hour != self.h0)
        {
            return Err(Closed::Coverage);
        }
        Ok(input)
    }

    pub(crate) fn verify_capture(
        &self,
        store: &SeedStore,
        pin: &seed::Receipt,
    ) -> Result<CorrectionPin, Closed> {
        self.prepare(store, pin)?.commitment(
            &self.op,
            self.header.exposure,
            self.header.archive,
            pin,
        )
    }

    pub async fn capture<F>(
        &self,
        store: &SeedStore,
        launch: impl FnOnce(WorkerRequest) -> F,
    ) -> Result<seed::Receipt, Closed>
    where
        F: Future<Output = Result<(Expected, UnixStream), Closed>>,
    {
        self.journal(store)?;
        store
            .capture_gap_or_replay(&self.header, || launch(self.worker_request()))
            .await
    }

    /// The external receipt is mandatory even on retry. Both journal
    /// sections and the worker's entire body are checked before dispatch.
    pub async fn apply(
        &self,
        store: &SeedStore,
        pin: &seed::Receipt,
        sink: &mut impl GapSink,
    ) -> Result<Vec<Uuid>, GapError> {
        self.prepare(store, pin)
            .map_err(|_| GapError::Evidence("held_batch"))?
            .dispatch(sink)
            .await
    }

    pub(crate) fn prepare(
        &self,
        store: &SeedStore,
        pin: &seed::Receipt,
    ) -> Result<PreparedGap, Closed> {
        let (proof, source, actuals) = self.read(store, pin)?;
        let rows = gap::plan_corrections(
            &proof,
            &source,
            &actuals,
            self.decision.bound.ordinary_until,
        )
        .map_err(|_| Closed::Coverage)?;
        Ok(PreparedGap {
            decision: self.decision.clone(),
            proof,
            rows,
        })
    }

    fn read(
        &self,
        store: &SeedStore,
        pin: &seed::Receipt,
    ) -> Result<(GapProof, HourlyEvidence, gap::ControlPlaneActuals), Closed> {
        let journal = self.journal(store)?;
        let mut body = store.gap_body(&self.header)?.ok_or(Closed::Partial)?;
        if body.receipt() != pin {
            return Err(Closed::Conflict);
        }
        let mut rows = Vec::new();
        while let Some(page) = body.next_page()? {
            for row in page {
                let k = row.key;
                rows.push(ActualRow {
                    key: GapKey {
                        organization_id: k.organization,
                        project_id: k.project,
                        env_kind: k.environment,
                        source_class: k.source,
                        hour_utc: k.hour,
                    },
                    open: row.open,
                    sealed: row.sealed,
                    late: row.late,
                    correction: row.correction,
                    credits: 0,
                });
            }
        }
        self.project(journal, rows, ReceiptRef::from(pin))
    }

    fn project(
        &self,
        journal: JournalInput,
        rows: Vec<ActualRow>,
        actuals: ReceiptRef,
    ) -> Result<(GapProof, HourlyEvidence, gap::ControlPlaneActuals), Closed> {
        let r = request(&self.header);
        let cp = ConsumerActuals {
            kind: ActualsKind::SeedGapActuals,
            operation_id: r.operation_id,
            scope: r.organization_scope.clone(),
            rows,
            tombstones: BTreeMap::new(),
        };
        let (rows, overlap) = hours::project(journal.counts, &journal.retained)?;
        let net = seed_gap_actuals(&cp, r.operation_id, &r.organization_scope, overlap)
            .map_err(|_| Closed::CountOverflow)?;
        let source = HourlyEvidence::Covered(CoveredEvidence {
            request: r.clone(),
            source_cut: SourceCut {
                dataset_id: r.dataset_id,
                activation_id: r.activation_id,
                epoch: r.epoch,
                txid: journal.cursor.position.map(|p| p.txid),
                seq: journal.cursor.position.map(|p| p.seq),
            },
            source_snapshot_id: journal.snapshot,
            rows,
        });
        Ok((proof(&self.header, self.h0, actuals)?, source, net))
    }
}

fn proof(header: &Header, h0: DateTime<Utc>, actuals: ReceiptRef) -> Result<GapProof, Closed> {
    let r = request(header);
    let receipt = |v: ReceiptRef| Receipt {
        id: v.id,
        sha256: v.sha256,
    };
    let position = header.cut.position.ok_or(Closed::Provenance)?;
    Ok(GapProof {
        operation_id: r.operation_id,
        ordinary_certificate_id: header.certificate_id,
        held: HeldCursor {
            dataset_id: r.dataset_id,
            activation_id: r.activation_id,
            epoch: r.epoch,
            txid: Some(i64::try_from(position.txid).map_err(|_| Closed::Provenance)?),
            seq: Some(position.seq),
        },
        actuals: receipt(actuals),
        source: receipt(header.source),
        exposure: receipt(header.exposure),
        scope: r.organization_scope,
        from_hour: r.from_hour,
        to_hour: r.to_hour,
        h0_hour: Some(h0),
    })
}

//! Only a previously adjudicated, pinned same-branch decision can resume.
//! Reconstituting it must not query a post-archive database for its old cut.
use super::{
    BeforeArchive, Closed, ExposureSnapshot, Operation, OriginIdentity, Position, Prearchive,
    ReceiptRef, RecoverySeal, SeedStore, seed,
};
use crate::restore::core::adjudication::{ExposureState, ParentHighwater, RecoverySuffix};

/// Independent audit copy of exactly what the actor held. An unchanged
/// but lagging cursor must be distinguishable from a generation switch.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HeldWindow {
    pub cursor: seed::Cursor,
    #[serde(deserialize_with = "serde::Deserialize::deserialize")]
    pub status: Option<uuid::Uuid>,
}

impl HeldWindow {
    pub(crate) fn check(op: &Operation, held: Option<Self>) -> Result<(), Closed> {
        if op.unchanged_journal()? != held.is_some() {
            return Err(Closed::Conflict);
        }
        if let Some(window) = held {
            window.cursor.validate()?;
            if window.cursor.origin != op.target
                || window.cursor.position > op.source.frozen_cut.position
                || window.status != op.live_window_reference(window.cursor)?
            {
                return Err(Closed::Conflict);
            }
        }
        Ok(())
    }
}

pub(super) fn wire(p: Position) -> seed::Position {
    seed::Position {
        txid: p.txid,
        seq: p.seq,
    }
}
fn local(p: seed::Position) -> Position {
    Position {
        txid: p.txid,
        seq: p.seq,
    }
}

impl BeforeArchive {
    pub(crate) fn held_window(&self) -> Result<Option<HeldWindow>, Closed> {
        let held = self.op.unchanged_journal()?.then_some(HeldWindow {
            cursor: self.record.source.envelope.cursor,
            status: self.record.live_window,
        });
        HeldWindow::check(&self.op, held)?;
        Ok(held)
    }

    pub(crate) fn snapshot(&self) -> Result<ExposureSnapshot, Closed> {
        restore(&self.record).map(|(_, snapshot)| snapshot)
    }

    /// Store the returned pin in the independent restore operation before
    /// any archive load. A missing or interrupted reservation is not a retry.
    pub fn freeze(&self, store: &SeedStore) -> Result<ReceiptRef, Closed> {
        self.check_bodies(store)?;
        store.pin_prearchive(&self.record)
    }
    fn check_bodies(&self, store: &SeedStore) -> Result<super::JournalInput, Closed> {
        let input = store.gap_journal(&self.header)?;
        if input.seal != self.record.seal
            || input.operation != self.op
            || input.positions != self.positions
            || input.retained.keys().any(|k| k.hour != self.h0)
        {
            return Err(Closed::Coverage);
        }
        Ok(input)
    }

    pub fn resume(
        store: &SeedStore,
        op: &Operation,
        expected: ReceiptRef,
    ) -> Result<(Self, RecoverySeal), Closed> {
        let (decision, seal, _) = Self::reopen_inputs(store, op, expected)?;
        Ok((decision, seal))
    }

    pub(super) fn reopen_inputs(
        store: &SeedStore,
        op: &Operation,
        expected: ReceiptRef,
    ) -> Result<(Self, RecoverySeal, super::JournalInput), Closed> {
        let saved = store.read_prearchive(op.operation_id, op.target, expected)?;
        let (decision, seal) = Self::from_record(saved, op, expected)?;
        let input = decision.check_bodies(store)?;
        Ok((decision, seal, input))
    }

    // Verifies the pinned decision, not the underlying files. Only used
    // with an independent digest of the complete ordered correction list.
    pub(super) fn from_record(
        saved: Prearchive,
        op: &Operation,
        expected: ReceiptRef,
    ) -> Result<(Self, RecoverySeal), Closed> {
        if &saved.operation != op {
            return Err(Closed::Conflict);
        }
        let (seal, journal) = restore(&saved)?;
        let held = seed::HeldSource {
            source: saved.source,
            overlap: saved.overlap,
        };
        let decision = Self::check(op, &seal, &journal, &[], &held, expected.id)?;
        if decision.pin() != expected {
            return Err(Closed::Conflict);
        }
        Ok((decision, seal))
    }
}

fn restore(saved: &Prearchive) -> Result<(RecoverySeal, ExposureSnapshot), Closed> {
    let op = &saved.operation;
    let seal = saved.seal.clone();
    let origin = OriginIdentity {
        dataset_id: seal.dataset_id,
        activation_id: seal.activation_id,
        epoch: seal.epoch,
    };
    let covered_cut = Some(local(saved.highwater));
    let journal = ExposureSnapshot {
        oldest: Some(saved.oldest),
        h0_hour: Some(saved.h0),
        h0_positions: Some(saved.positions),
        frozen_cut: op.source.frozen_cut,
        highwater: ParentHighwater {
            state: ExposureState::KnownClear,
            origin: origin.clone(),
            covered_cut,
            qualified_floor_p: Some(saved.floor),
            continuity_id: Some(saved.seal.continuity_id),
        },
        suffix: RecoverySuffix {
            origin,
            after: covered_cut,
            cut: saved.suffix_cut.map(local),
            count: saved.suffix_count,
            min_accepted_at: saved.suffix_min,
            all_hours: true,
        },
    };
    Ok((seal, journal))
}

impl BeforeArchive {
    /// A fixed launcher supplies two source peers, then a fresh sampler
    /// status reader. Even a replay must prove that the hold committed.
    pub async fn capture<F, G>(
        store: &SeedStore,
        op: &Operation,
        journal: &ExposureSnapshot,
        exposure_id: uuid::Uuid,
        launch: Option<impl FnOnce() -> F>,
        confirm: impl FnOnce(seed::Receipt) -> G,
    ) -> Result<Self, Closed>
    where
        F: std::future::Future<Output = Result<seed::sink_actor::verification::Producers, Closed>>,
        G: std::future::Future<
                Output = Result<(seed::sink_actor::Expected, tokio::net::UnixStream), Closed>,
            >,
    {
        journal
            .check_operation(op)
            .map_err(|_| Closed::Provenance)?;
        let (held, seal) = match launch {
            Some(start) => store.capture_certified(op, start).await?,
            None => store.read_certified(op)?,
        };
        let pre = Self::check(op, &seal, journal, &[], &held, exposure_id)?;
        pre.check_bodies(store)?;
        store.confirm_held(op, &held.source, confirm).await?;
        Ok(pre)
    }
}

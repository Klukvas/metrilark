//! Replay both complete journal bodies. A projection of the retained suffix
//! must be an ordered subset of this exact hourly source, per bill class.
use super::{ArtifactKind, Binding, Closed, DigestState, Header, ReceiptRef, Record, SeedStore};
use crate::budget_sampler::seed::{Cursor, HeldSource, Operation, QuotaKey};
use crate::budget_sampler::seed::{OrganizationScope, Position};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// The SQL and actor readers hash the same strict sequence of first-hour
/// positions. Fixed-width encoding makes this independent of pagination.
#[derive(Debug, Default)]
pub struct PositionDigest(Sha256);
impl PositionDigest {
    pub fn push(&mut self, position: Position) {
        self.0.update(position.txid.to_be_bytes());
        self.0.update(position.seq.to_be_bytes());
    }
    pub fn finish(self) -> [u8; 32] {
        self.0.finalize().into()
    }
}

#[derive(Debug)]
pub struct JournalInput {
    pub operation: Operation,
    pub seal: metrilark_metering::restore_capture::RecoverySeal,
    pub cursor: Cursor,
    pub snapshot: String,
    pub positions: [u8; 32],
    pub counts: BTreeMap<QuotaKey, i64>,
    pub retained: BTreeMap<QuotaKey, i64>,
}

impl SeedStore {
    fn replay_input(
        &self,
        binding: &Binding,
        kind: ArtifactKind,
        pin: ReceiptRef,
        mut visit: impl FnMut(Record) -> Result<(), Closed>,
    ) -> Result<(), Closed> {
        let mut b = binding.clone();
        b.kind = kind;
        let (receipt, _) = self.pinned_input(&b)?;
        if ReceiptRef::from(&receipt) != pin {
            return Err(Closed::Conflict);
        }
        let mut body = self.open_body(&receipt)?;
        let mut hash = DigestState::default();
        loop {
            let (page, done) = body.page()?;
            for record in page {
                hash.add(&record)?;
                visit(record)?;
            }
            if done {
                break;
            }
        }
        if hash.envelope(b, receipt.envelope.cursor) != receipt.envelope {
            return Err(Closed::Partial);
        }
        Ok(())
    }

    /// The raw first generation is hourly. Never interpret a folded prior
    /// seed as hourly without replaying its separate provenance chain.
    pub fn gap_journal(&self, h: &Header) -> Result<JournalInput, Closed> {
        h.validate()?;
        h.check_inputs(self)?;
        self.read_inputs(&h.binding, h.cut, h.source, h.overlap)
    }

    /// The ordinary replay has no gap, exposure receipt or corrections.
    /// Require the original certified pair at the exact frozen cut.
    pub fn retained_journal(&self, op: &Operation) -> Result<(HeldSource, JournalInput), Closed> {
        if !op.unchanged_journal()? || op.source.cp_cursor.position.is_none() {
            return Err(Closed::Provenance);
        }
        let (held, seal) = self.read_certified(op)?;
        if held.source.envelope.cursor != op.source.frozen_cut {
            return Err(Closed::Coverage);
        }
        let input = self.read_inputs(
            &held.source.envelope.binding,
            op.source.cp_cursor,
            ReceiptRef::from(&held.source),
            ReceiptRef::from(&held.overlap),
        )?;
        if input.operation != *op || input.cursor != op.source.frozen_cut || input.seal != seal {
            return Err(Closed::Conflict);
        }
        Ok((held, input))
    }

    fn read_inputs(
        &self,
        binding: &Binding,
        cut: Cursor,
        source_pin: ReceiptRef,
        overlap_pin: ReceiptRef,
    ) -> Result<JournalInput, Closed> {
        let mut source = None;
        let mut counts = BTreeMap::new();
        self.replay_input(binding, ArtifactKind::SeedSource, source_pin, |record| {
            match record {
                Record::Source {
                    operation,
                    cursor,
                    snapshot,
                    true_hourly,
                    ordinary: Some(seal),
                } if source.is_none() => {
                    if !true_hourly {
                        return Err(Closed::FoldedOnly);
                    }
                    source = Some((operation, cursor, snapshot, *seal));
                }
                Record::Quota { row } if source.is_some() => {
                    row.key.validate()?;
                    if !binding.scope.contains(&row.key)
                        || row.count < 0
                        || counts
                            .last_key_value()
                            .is_some_and(|(key, _)| key >= &row.key)
                    {
                        return Err(Closed::Coverage);
                    }
                    if counts.len() >= 20_000 {
                        return Err(Closed::Cap);
                    }
                    counts.insert(row.key, row.count);
                }
                _ => return Err(Closed::Envelope),
            }
            Ok(())
        })?;
        let (operation, cursor, snapshot, seal) = source.ok_or(Closed::Partial)?;
        if (cursor.position.is_none() && !counts.is_empty())
            || cursor.position > operation.source.frozen_cut.position
        {
            return Err(Closed::Coverage);
        }
        let mut header = false;
        let mut positions = PositionDigest::default();
        let mut after = cut.position;
        let mut retained = BTreeMap::<QuotaKey, i64>::new();
        self.replay_input(binding, ArtifactKind::SeedOverlap, overlap_pin, |record| {
            match record {
                Record::Overlap { .. } | Record::OverlapRecaptured { .. } if !header => {
                    header = true
                }
                Record::OutsideOrganization { position }
                    if header
                        && matches!(operation.scope.organization, OrganizationScope::One(_)) =>
                {
                    Cursor {
                        origin: cursor.origin,
                        position: Some(position),
                    }
                    .validate()?;
                    if Some(position) <= after
                        || Some(position) > operation.source.frozen_cut.position
                    {
                        return Err(Closed::Coverage);
                    }
                    positions.push(position);
                    after = Some(position);
                }
                Record::Retained { row } if header => {
                    positions.push(row.position);
                    Cursor {
                        origin: cursor.origin,
                        position: Some(row.position),
                    }
                    .validate()?;
                    if Some(row.position) <= after
                        || Some(row.position) > operation.source.frozen_cut.position
                        || row.quota.count != 1
                    {
                        return Err(Closed::Coverage);
                    }
                    if Some(row.position) > cursor.position {
                        return Err(Closed::PendingOverlap);
                    }
                    let total = counts.get(&row.quota.key).ok_or(Closed::Coverage)?;
                    let n = retained.entry(row.quota.key).or_default();
                    *n = n.checked_add(1).ok_or(Closed::CountOverflow)?;
                    if *n > *total {
                        return Err(Closed::Coverage);
                    }
                    after = Some(row.position);
                    if retained.len() + counts.len() > 20_000 {
                        return Err(Closed::Cap);
                    }
                }
                _ => return Err(Closed::Envelope),
            }
            Ok(())
        })?;
        if !header {
            return Err(Closed::Partial);
        }
        Ok(JournalInput {
            seal,
            operation,
            cursor,
            snapshot,
            counts,
            positions: positions.finish(),
            retained,
        })
    }
}

//! Complete source and overlap readbacks; zero rows mean zero only with a header.
use super::{
    ArtifactKind, Closed, Cursor, FinalLedgerReceipt, Operation, Receipt, Record, SeedControlPlane,
    SeedProducer, SeedSink,
};
use super::{capture::Hourly, stream::Replay};

impl<S: SeedSink, C: SeedControlPlane> SeedProducer<S, C> {
    pub(super) async fn check_source(
        &mut self,
        operation: &Operation,
        source: &Receipt,
    ) -> Result<(), Closed> {
        check_source(&mut self.sink, operation, source).await
    }

    pub(super) async fn hourly(
        &mut self,
        operation: &Operation,
        cursor: Cursor,
    ) -> Result<Hourly, Closed> {
        hourly(&mut self.sink, operation, cursor).await
    }

    pub(super) async fn check_overlap(
        &mut self,
        operation: &Operation,
        source: &Receipt,
        overlap: &Receipt,
    ) -> Result<(), Closed> {
        if overlap.envelope.binding != operation.binding(ArtifactKind::SeedOverlap)
            || overlap.envelope.cursor != source.envelope.cursor
        {
            return Err(Closed::Conflict);
        }
        let mut source_replay = Replay::new(source.clone())?;
        let mut coverage = Hourly::new();
        let mut source_snapshot = None;
        let mut raw = false;
        while let Some(page) = source_replay.page(&mut self.sink).await? {
            for record in page {
                match record {
                    Record::Source {
                        snapshot,
                        true_hourly,
                        ..
                    } => {
                        source_snapshot = Some(snapshot);
                        raw = true_hourly;
                    }
                    Record::Quota { row } if raw => {
                        if coverage.len() >= 20_000 {
                            return Err(Closed::Cap);
                        }
                        coverage.insert(row.key, row.count);
                    }
                    _ => {}
                }
            }
        }
        if !raw {
            coverage = self.hourly(operation, source.envelope.cursor).await?;
        }
        let mut replay = Replay::new(overlap.clone())?;
        let mut header = false;
        let mut last = operation.source.cp_cursor.position;
        let mut counts = Hourly::new();
        while let Some(page) = replay.page(&mut self.sink).await? {
            for record in page {
                match record {
                    Record::Overlap {
                        operation: actual,
                        source: actual_source,
                        snapshot,
                    } if !header => {
                        if actual != *operation
                            || actual_source != *source
                            || Some(snapshot) != source_snapshot
                        {
                            return Err(Closed::Coverage);
                        }
                        header = true;
                    }
                    Record::OverlapRecaptured {
                        operation: actual,
                        source: actual_source,
                        source_snapshot: original_snapshot,
                        snapshot,
                        source_sha256,
                    } if !header => {
                        if actual != *operation
                            || actual_source != *source
                            || Some(original_snapshot) != source_snapshot
                            || snapshot.is_empty()
                            || source_sha256 != source.envelope.sha256
                        {
                            return Err(Closed::Coverage);
                        }
                        header = true;
                    }
                    Record::OutsideOrganization { position }
                        if header
                            && matches!(
                                operation.scope.organization,
                                super::OrganizationScope::One(_)
                            ) =>
                    {
                        Cursor {
                            origin: source.envelope.cursor.origin,
                            position: Some(position),
                        }
                        .validate()?;
                        if Some(position) <= last
                            || Some(position) > operation.source.frozen_cut.position
                        {
                            return Err(Closed::Coverage);
                        }
                        last = Some(position);
                    }
                    Record::Retained { row } if header => {
                        row.quota.key.validate()?;
                        if Some(row.position) <= last
                            || Some(row.position) > operation.source.frozen_cut.position
                            || row.quota.count != 1
                            || !operation.scope.contains(&row.quota.key)
                        {
                            return Err(Closed::Coverage);
                        }
                        if Some(row.position) > source.envelope.cursor.position {
                            return Err(Closed::PendingOverlap);
                        }
                        let next = counts
                            .get(&row.quota.key)
                            .copied()
                            .unwrap_or(0)
                            .checked_add(1)
                            .ok_or(Closed::Cap)?;
                        if next > coverage.get(&row.quota.key).copied().unwrap_or(0) {
                            return Err(Closed::Coverage);
                        }
                        if counts.len() + coverage.len() > 20_000 {
                            return Err(Closed::Cap);
                        }
                        counts.insert(row.quota.key, next);
                        last = Some(row.position);
                    }
                    _ => return Err(Closed::Envelope),
                }
            }
        }
        if !header {
            return Err(Closed::Partial);
        }
        Ok(())
    }

    pub(super) async fn check_final_receipt(
        &mut self,
        input: &Receipt,
        ledger: &FinalLedgerReceipt,
    ) -> Result<(), Closed> {
        check_final_receipt(&mut self.sink, input, ledger).await
    }
}

pub(super) async fn check_final_receipt(
    sink: &mut impl SeedSink,
    input: &Receipt,
    ledger: &FinalLedgerReceipt,
) -> Result<(), Closed> {
    let mut replay = Replay::new(input.clone())?;
    let page = replay.page(sink).await?.ok_or(Closed::Partial)?;
    match page.first() {
        Some(Record::Input { ledger: actual, .. }) if actual == ledger => Ok(()),
        _ => Err(Closed::FinalReceipt),
    }
}

pub(super) async fn check_source(
    sink: &mut impl SeedSink,
    operation: &Operation,
    source: &Receipt,
) -> Result<(), Closed> {
    if source.envelope.binding != operation.binding(ArtifactKind::SeedSource) {
        return Err(Closed::Conflict);
    }
    let mut replay = Replay::new(source.clone())?;
    let mut header = false;
    let mut last = None;
    let mut provenance = std::collections::VecDeque::new();
    let mut prior_seen = false;
    let mut folded_keys = std::collections::BTreeSet::new();
    let mut source_hourly = false;
    while let Some(page) = replay.page(sink).await? {
        for record in page {
            match record {
                Record::Source {
                    operation: actual,
                    cursor,
                    snapshot,
                    true_hourly,
                    ordinary,
                } if !header => {
                    if let Some(seal) = ordinary {
                        super::sink_actor::certified::validate(operation, &seal)?;
                    }
                    if actual != *operation
                        || cursor != source.envelope.cursor
                        || snapshot.is_empty()
                        || cursor.origin != operation.source.cp_cursor.origin
                        || (true_hourly && cursor.origin.epoch != 1)
                    {
                        return Err(Closed::Provenance);
                    }
                    if !true_hourly {
                        hourly(sink, operation, cursor).await?;
                    }
                    source_hourly = true_hourly;
                    header = true;
                }
                Record::Quota { row } if header => {
                    if !provenance.is_empty() {
                        return Err(Closed::Partial);
                    }
                    row.key.validate()?;
                    if (row.count < 0 && !folded_keys.contains(&row.key))
                        || !operation.scope.contains(&row.key)
                        || last.as_ref().is_some_and(|key| key >= &row.key)
                    {
                        return Err(Closed::Envelope);
                    }
                    last = Some(row.key);
                }
                Record::PriorSeed { marker, input }
                    if header && !source_hourly && !prior_seen && last.is_none() =>
                {
                    if operation.source.prior_input_body.as_ref() != Some(&input)
                        || marker.target != source.envelope.cursor.origin
                        || marker.cut.position > source.envelope.cursor.position
                    {
                        return Err(Closed::Provenance);
                    }
                    provenance = super::provenance::prior_seed(sink, operation, &marker).await?;
                    if provenance.pop_front() != Some(Record::PriorSeed { marker, input }) {
                        return Err(Closed::Provenance);
                    }
                    prior_seen = true;
                }
                Record::FoldedKey { key } if prior_seen && last.is_none() => {
                    if provenance.pop_front() != Some(Record::FoldedKey { key: key.clone() }) {
                        return Err(Closed::Provenance);
                    }
                    folded_keys.insert(key);
                }
                _ => return Err(Closed::Envelope),
            }
        }
    }
    if !header || !provenance.is_empty() || (source.envelope.cursor.origin.epoch > 1 && !prior_seen)
    {
        return Err(Closed::Partial);
    }
    Ok(())
}

pub(super) async fn hourly(
    sink: &mut impl SeedSink,
    operation: &Operation,
    cursor: Cursor,
) -> Result<Hourly, Closed> {
    let receipt = operation
        .source
        .hourly_body
        .as_ref()
        .ok_or(Closed::FoldedOnly)?;
    if receipt.envelope.binding.kind != ArtifactKind::SeedSource
        || receipt.envelope.binding.scope != operation.scope
        || receipt.envelope.cursor != cursor
        || receipt.envelope.binding.operation_id == operation.operation_id
    {
        return Err(Closed::Coverage);
    }
    let mut replay = Replay::new(receipt.clone())?;
    let mut header = false;
    let mut rows = Hourly::new();
    while let Some(page) = replay.page(sink).await? {
        for record in page {
            match record {
                Record::Source {
                    operation: actual_operation,
                    cursor: actual,
                    true_hourly: true,
                    snapshot,
                    ..
                } if !header => {
                    if actual != cursor
                        || snapshot.is_empty()
                        || actual_operation.binding(ArtifactKind::SeedSource)
                            != receipt.envelope.binding
                    {
                        return Err(Closed::Coverage);
                    }
                    header = true;
                }
                Record::Quota { row } | Record::Hourly { row } if header => {
                    row.key.validate()?;
                    if row.count < 0
                        || !operation.scope.contains(&row.key)
                        || rows.len() >= 20_000
                        || rows.insert(row.key, row.count).is_some()
                    {
                        return Err(Closed::Coverage);
                    }
                }
                _ => return Err(Closed::Coverage),
            }
        }
    }
    if !header {
        return Err(Closed::Partial);
    }
    Ok(rows)
}

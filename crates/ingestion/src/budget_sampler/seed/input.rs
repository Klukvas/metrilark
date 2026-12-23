//! Stable final seed image: CP window-fold rows followed by exact journal suffix.
use super::fetch::{LedgerImage, add_bytes};
use super::sql;
use super::stream::{Record, Replay, SeedSink, SeedStream, encode};
use super::types::{
    ArtifactKind, Closed, Cursor, FinalLedgerReceipt, LedgerRow, Marker, Operation, QuotaRow,
    Receipt, RetainedRow, SeedEvent,
};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use std::collections::VecDeque;

/// The whole input, built in memory before the sink slot is reserved: the
/// sink is then fed with no CP session and no journal transaction open.
/// Rows stay typed until they are pulled; only the header and the tail are
/// whole records, so the largest `Record` variant is never multiplied.
#[derive(Debug)]
pub(crate) struct BufferedInput {
    header: Option<Record>,
    ledger: VecDeque<LedgerRow>,
    suffix: VecDeque<RetainedRow>,
    tail: Option<Record>,
    cut: Cursor,
}

impl SeedStream for BufferedInput {
    async fn next(&mut self) -> Result<Option<Record>, Closed> {
        if let Some(header) = self.header.take() {
            return Ok(Some(header));
        }
        if let Some(row) = self.ledger.pop_front() {
            return Ok(Some(Record::Ledger { row }));
        }
        if let Some(row) = self.suffix.pop_front() {
            return Ok(Some(Record::Suffix { row }));
        }
        Ok(self.tail.take())
    }
    fn cursor(&self) -> Result<Cursor, Closed> {
        Ok(self.cut)
    }
}

/// Header and CP rows, then the exact journal suffix after the CP cursor in
/// one short REPEATABLE READ snapshot (⊥ reads without a lower bound).
pub(crate) async fn buffer_input(
    connection: &mut PgConnection,
    operation: &Operation,
    source: &Receipt,
    ledger: &FinalLedgerReceipt,
    image: LedgerImage,
    events: &mut (dyn FnMut(SeedEvent) + Send),
) -> Result<BufferedInput, Closed> {
    let header = Record::Input {
        operation: operation.clone(),
        source: source.clone(),
        ledger: ledger.clone(),
    };
    let mut bytes = add_bytes(image.bytes, encode(&header)?.len())?;
    let (_, horizon, _) = sql::begin_read(connection).await?;
    let suffix = read_suffix(connection, operation, ledger.cursor, horizon, &mut bytes).await;
    // The suffix's own reason wins over a failed end of the read snapshot;
    // a failed ROLLBACK is still reported.
    let (rows, cut) = match suffix {
        Ok(found) => {
            super::super::sql::commit(connection)
                .await
                .map_err(|_| Closed::Database)?;
            found
        }
        Err(reason) => {
            if let Err(failure) = super::super::sql::rollback(connection).await {
                events(super::session::rollback_failed(&failure));
            }
            return Err(reason);
        }
    };
    let tail = Record::Cut { cursor: cut };
    add_bytes(bytes, encode(&tail)?.len())?;
    Ok(BufferedInput {
        header: Some(header),
        ledger: image.rows,
        suffix: rows,
        tail: Some(tail),
        cut,
    })
}

async fn read_suffix(
    connection: &mut PgConnection,
    operation: &Operation,
    mut cut: Cursor,
    horizon: u64,
    bytes: &mut u64,
) -> Result<(VecDeque<RetainedRow>, Cursor), Closed> {
    let state = sql::state(connection).await?;
    if state.meta != operation.target
        || !state.active
        || state
            .operation_id
            .is_some_and(|id| id != operation.operation_id)
    {
        return Err(Closed::Provenance);
    }
    let mut rows = VecDeque::new();
    loop {
        let page = sql::events(connection, cut.position, horizon).await?;
        if page.is_empty() {
            return Ok((rows, cut));
        }
        for row in page {
            cut.position = Some(row.position);
            let size = encode(&Record::Suffix { row: row.clone() })?.len();
            *bytes = add_bytes(*bytes, size)?;
            rows.push_back(row);
        }
    }
}

/// The quota rows of a validated input, read back before the apply
/// transaction so that transaction holds DML only.
pub(crate) async fn quota_image(
    sink: &mut impl SeedSink,
    input: &Receipt,
) -> Result<Vec<QuotaRow>, Closed> {
    let mut replay = Replay::new(input.clone())?;
    let mut counts = std::collections::BTreeMap::new();
    while let Some(page) = replay.page(sink).await? {
        for row in page.into_iter().filter_map(|record| match record {
            Record::Ledger { row } => Some(row.quota),
            Record::Suffix { row } => Some(row.quota),
            _ => None,
        }) {
            let count = counts.entry(row.key).or_insert(0i128);
            *count = count
                .checked_add(i128::from(row.count))
                .ok_or(Closed::CountOverflow)?;
        }
    }
    counts
        .into_iter()
        .map(|(key, count)| {
            Ok(QuotaRow {
                key,
                count: i64::try_from(count).map_err(|_| Closed::CountOverflow)?,
            })
        })
        .collect()
}

/// Validates the entire immutable body before the first quota DML. The rows
/// to write are read back separately ([`quota_image`]), also before BEGIN.
pub(crate) async fn validate_input(
    sink: &mut impl SeedSink,
    operation: &Operation,
    source: &Receipt,
    input: &Receipt,
) -> Result<Marker, Closed> {
    if input.envelope.binding != operation.binding(ArtifactKind::SeedInput) {
        return Err(Closed::Conflict);
    }
    if operation.scope.organization != super::OrganizationScope::All {
        return Err(Closed::Scope);
    }
    let mut replay = Replay::new(input.clone())?;
    let mut phase = 0u8;
    let mut ledger = None;
    let mut digest = Sha256::new();
    let mut cut = None;
    let mut last = None;
    while let Some(page) = replay.page(sink).await? {
        for record in page {
            match record {
                Record::Input {
                    operation: actual,
                    source: actual_source,
                    ledger: receipt,
                } if phase == 0 => {
                    if actual != *operation
                        || actual_source != *source
                        || receipt.operation_id != operation.operation_id
                        || receipt.target != operation.target
                        || receipt.cursor.origin != operation.target
                        || receipt.receipt_id.is_nil()
                    {
                        return Err(Closed::FinalReceipt);
                    }
                    receipt.cursor.validate()?;
                    last = receipt.cursor.position;
                    ledger = Some(receipt);
                    phase = 1;
                }
                Record::Ledger { row } if phase == 1 => {
                    row.validate()?;
                    digest.update(encode(&Record::Ledger { row })?);
                }
                Record::Suffix { row } if phase == 1 || phase == 2 => {
                    if Some(row.position) <= last || row.quota.count != 1 {
                        return Err(Closed::Provenance);
                    }
                    Cursor {
                        origin: operation.target,
                        position: Some(row.position),
                    }
                    .validate()?;
                    row.quota.key.validate()?;
                    last = Some(row.position);
                    phase = 2;
                }
                Record::Cut { cursor } if phase == 1 || phase == 2 => {
                    if cursor.origin != operation.target
                        || cursor.position != last
                        || cursor != input.envelope.cursor
                    {
                        return Err(Closed::Provenance);
                    }
                    cut = Some(cursor);
                    phase = 3;
                }
                _ => return Err(Closed::Envelope),
            }
        }
    }
    let ledger = ledger.ok_or(Closed::Partial)?;
    let actual: [u8; 32] = digest.finalize().into();
    if phase != 3 || actual != ledger.counts_sha256 {
        return Err(Closed::FinalReceipt);
    }
    Ok(Marker {
        operation_id: operation.operation_id,
        target: operation.target,
        source_sha256: source.envelope.sha256,
        input_sha256: input.envelope.sha256,
        cut: cut.ok_or(Closed::Partial)?,
        ledger_final_receipt_id: ledger.receipt_id,
        verified: false,
    })
}

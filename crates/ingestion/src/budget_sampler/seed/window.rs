//! Capture once after commit, before admission. Only a pinned receipt can
//! be reused later. Never compare a live, advanced quota table with old CP.
use super::StagedInput;
use super::{
    ArtifactKind, Closed, FinalLedgerReceipt, Marker, Operation, QuotaKey, QuotaRow,
    SeedControlPlane, SeedProducer, SeedSink, evidence, input, session, session::committed_marker,
    sql, status,
};
use crate::journal_readback::derived_uuid;
use metrilark_metering::{OrganizationScope, OriginIdentity, VerifiedSeed, WindowConsistency};
use sqlx::PgConnection;
use sqlx::postgres::PgConnectOptions;

impl<S: SeedSink, C: SeedControlPlane> SeedProducer<S, C> {
    /// Compare the committed image with the folded ledger and its exact
    /// suffix. This proof supplies only the window side of verification.
    pub async fn read_seed_window(
        &mut self,
        operation: &Operation,
        ledger: &FinalLedgerReceipt,
    ) -> Result<WindowConsistency, Closed> {
        let proof = reconstruct(&mut self.sink, operation, ledger).await?;
        let marker = &proof.staged.marker;
        let result = async {
            sql::begin_read(&mut self.connection).await?;
            let state = sql::state(&mut self.connection).await?;
            if committed_marker(operation, &state)? != marker || state.cursor != marker.cut {
                return Err(Closed::SourceChanged);
            }
            compare_pages(&mut self.connection, &proof.image).await
        }
        .await;
        let ended = self.end_read(result.is_ok()).await;
        let observed = result?;
        ended?;
        if proof.window.cp_seed_snapshot_plus_suffix != observed {
            return Err(Closed::Conflict);
        }
        Ok(WindowConsistency::VerifiedSeed(proof.window))
    }

    /// An exact retry may see a cursor past the seed cut. Never mint a
    /// replacement pin in that case, even if the quota totals happen to match.
    pub async fn resume_seed_window(
        &mut self,
        operation: &Operation,
        ledger: &FinalLedgerReceipt,
        pin: uuid::Uuid,
    ) -> Result<(StagedInput, WindowConsistency), Closed> {
        let proof = reconstruct(&mut self.sink, operation, ledger).await?;
        proof.confirm(pin, &self.read_verified(operation).await?)
    }
}

/// Read the original seed proof after admission. The pin must come from the
/// trusted pre-admission operation, never from a fresh reconstruction. This
/// read does not stop the sampler or claim to verify the current quota table.
pub async fn confirm_seed_window(
    options: &PgConnectOptions,
    sink: &mut impl SeedSink,
    operation: &Operation,
    ledger: &FinalLedgerReceipt,
    pin: uuid::Uuid,
) -> Result<WindowConsistency, Closed> {
    Ok(replay_seed(options, sink, operation, ledger, pin).await?.1)
}

/// Read-only replay for a worker that does not own the active leader lock.
/// It cannot stage, fetch a new ledger snapshot, or apply a seed.
pub async fn replay_seed(
    options: &PgConnectOptions,
    sink: &mut impl SeedSink,
    operation: &Operation,
    ledger: &FinalLedgerReceipt,
    pin: uuid::Uuid,
) -> Result<(StagedInput, WindowConsistency), Closed> {
    let proof = reconstruct(sink, operation, ledger).await?;
    let current = status::observe(options).await?;
    proof.confirm(pin, committed_marker(operation, &current)?)
}

// This candidate becomes evidence only after a full SQL comparison or
// equality with a receipt previously issued by that comparison.
struct Candidate {
    staged: StagedInput,
    image: Vec<QuotaRow>,
    window: VerifiedSeed,
}

impl Candidate {
    fn confirm(
        self,
        pin: uuid::Uuid,
        current: &Marker,
    ) -> Result<(StagedInput, WindowConsistency), Closed> {
        if pin.is_nil() || self.window.marker_receipt_id != pin {
            return Err(Closed::Conflict);
        }
        if current != &self.staged.marker {
            return Err(Closed::SourceChanged);
        }
        Ok((self.staged, WindowConsistency::VerifiedSeed(self.window)))
    }
}

async fn reconstruct(
    sink: &mut impl SeedSink,
    operation: &Operation,
    ledger: &FinalLedgerReceipt,
) -> Result<Candidate, Closed> {
    operation.validate()?;
    let source = session::slot(sink, operation, ArtifactKind::SeedSource)
        .await?
        .ok_or(Closed::Partial)?;
    let staged = session::slot(sink, operation, ArtifactKind::SeedInput)
        .await?
        .ok_or(Closed::Partial)?;
    if source.receipt_id.is_nil()
        || staged.receipt_id.is_nil()
        || source.receipt_id == staged.receipt_id
    {
        return Err(Closed::Envelope);
    }
    evidence::check_source(sink, operation, &source).await?;
    evidence::check_final_receipt(sink, &staged, ledger).await?;
    let mut marker = input::validate_input(sink, operation, &source, &staged).await?;
    marker.verified = true;
    let image = input::quota_image(sink, &staged).await?;
    let expected = total(&image)?;
    let value = serde_json::to_string(&(operation, ledger, &source, &staged, &marker, expected))
        .map_err(|_| Closed::Envelope)?;
    let marker_receipt_id = derived_uuid("metrilark-committed-window-v1", &[&value]);
    let window = VerifiedSeed {
        operation_id: operation.operation_id,
        target: OriginIdentity {
            dataset_id: operation.target.dataset_id,
            activation_id: operation.target.activation_id,
            epoch: operation.target.epoch,
        },
        seed_receipt_id: source.receipt_id,
        input_receipt_id: staged.receipt_id,
        marker_receipt_id,
        cp_snapshot_hash: ledger.counts_sha256,
        cut_txid: marker.cut.position.map(|p| p.txid),
        cut_seq: marker.cut.position.map(|p| p.seq),
        organization_scope: OrganizationScope::All,
        seed_image_window_units: expected,
        cp_seed_snapshot_plus_suffix: expected,
    };
    Ok(Candidate {
        staged: StagedInput {
            source,
            input: staged,
            marker,
        },
        image,
        window,
    })
}

fn total(image: &[QuotaRow]) -> Result<i64, Closed> {
    let sum = image.iter().try_fold(0i128, |acc, row| {
        acc.checked_add(i128::from(row.count))
            .ok_or(Closed::CountOverflow)
    })?;
    i64::try_from(sum).map_err(|_| Closed::CountOverflow)
}

async fn compare_pages(
    connection: &mut PgConnection,
    mut expected: &[QuotaRow],
) -> Result<i64, Closed> {
    let mut after: Option<QuotaKey> = None;
    let mut sum = 0i128;
    loop {
        let page = sql::committed_page(connection, after.as_ref()).await?;
        let Some(last) = page.last() else {
            break;
        };
        expected = expected
            .strip_prefix(page.as_slice())
            .ok_or(Closed::Conflict)?;
        for row in &page {
            sum = sum
                .checked_add(i128::from(row.count))
                .ok_or(Closed::CountOverflow)?;
        }
        after = Some(last.key.clone());
    }
    if !expected.is_empty() {
        return Err(Closed::Partial);
    }
    i64::try_from(sum).map_err(|_| Closed::CountOverflow)
}

#[cfg(test)]
mod tests {
    use super::super::tests::row;
    use super::*;

    #[test]
    fn signed_totals_allow_intermediate_values_beyond_i64() {
        let image = [row(i64::MAX), row(1), row(-1)];
        assert_eq!(total(&image), Ok(i64::MAX));
        assert_eq!(total(&[row(i64::MAX), row(1)]), Err(Closed::CountOverflow));
    }
}

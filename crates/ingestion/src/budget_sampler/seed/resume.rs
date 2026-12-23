//! Resume only an absent overlap slot after re-proving the old image in a new snapshot.
use super::capture::{Hourly, OverlapStream, SourceStream};
use super::stream::{DigestState, Replay, SeedStream};
use super::{
    ArtifactKind, Closed, Operation, Receipt, Record, SeedControlPlane, SeedProducer, SeedSink,
};
use std::collections::VecDeque;

impl<S: SeedSink, C: SeedControlPlane> SeedProducer<S, C> {
    pub(super) async fn resume_overlap(
        &mut self,
        operation: &Operation,
        source: &Receipt,
    ) -> Result<Receipt, Closed> {
        let (source_snapshot, raw, ordinary) = source_header(&mut self.sink, source).await?;
        let (snapshot, _, clock) = super::sql::begin_read(&mut self.connection).await?;
        let result = async {
            let state = super::sql::state(&mut self.connection).await?;
            if matches!(
                state.phase.as_deref(),
                Some("held_old_source" | "final_staged")
            ) {
                return Err(Closed::Partial);
            }
            if state.cursor != source.envelope.cursor || state.meta != state.cursor.origin {
                return Err(Closed::SourceChanged);
            }
            let raw_source = state.cursor.origin.epoch == 1 && state.phase.is_none();
            if raw && !raw_source {
                return Err(Closed::SourceChanged);
            }
            let provenance = if raw_source {
                VecDeque::new()
            } else {
                let previous = state.marker.as_ref().ok_or(Closed::SourceChanged)?;
                super::provenance::prior_seed(&mut self.sink, operation, previous)
                    .await
                    .map_err(|_| Closed::SourceChanged)?
            };
            // This stream is used only to compare bytes, never published as a
            // new Source. Preserve the original header identity while reading
            // current provenance and quota rows in the new RR snapshot.
            let mut reconstructed = SourceStream {
                connection: &mut self.connection,
                operation: operation.clone(),
                cursor: state.cursor,
                snapshot: source_snapshot.clone(),
                true_hourly: raw,
                ordinary,
                provenance,
                header_sent: false,
                after: None,
                rows: VecDeque::new(),
                complete: false,
            };
            unchanged_source(&mut reconstructed, source).await?;
            let coverage = if raw {
                if !super::capture::retained_hours(&operation.scope, clock) {
                    return Err(Closed::Coverage);
                }
                None
            } else {
                Some(self.hourly(operation, state.cursor).await?)
            };
            let mut stream = OverlapStream {
                connection: &mut self.connection,
                operation: operation.clone(),
                source: source.clone(),
                snapshot,
                recaptured: Some((source_snapshot, source.envelope.sha256)),
                header_sent: false,
                after: operation.source.cp_cursor.position,
                rows: VecDeque::new(),
                complete: operation.source.frozen_cut.position.is_none(),
                coverage,
                retained: Hourly::new(),
            };
            self.sink
                .put(&operation.binding(ArtifactKind::SeedOverlap), &mut stream)
                .await
        }
        .await;
        let ended = self.end_read(result.is_ok()).await;
        let overlap = result?;
        ended?;
        Ok(overlap)
    }
}

/// The caller has already checked the complete immutable source body.
async fn source_header(
    sink: &mut impl SeedSink,
    source: &Receipt,
) -> Result<
    (
        String,
        bool,
        Option<Box<metrilark_metering::restore_capture::RecoverySeal>>,
    ),
    Closed,
> {
    let mut replay = Replay::new(source.clone())?;
    let page = replay.page(sink).await?.ok_or(Closed::Partial)?;
    match page.first() {
        Some(Record::Source {
            snapshot,
            true_hourly,
            ordinary,
            ..
        }) => Ok((snapshot.clone(), *true_hourly, ordinary.clone())),
        _ => Err(Closed::Partial),
    }
}

/// Compare the full canonical source image, including header, prior marker,
/// prior input receipt, folded keys, and all quota rows, before reserving overlap.
pub(super) async fn unchanged_source(
    stream: &mut (impl SeedStream + Send),
    source: &Receipt,
) -> Result<(), Closed> {
    let mut digest = DigestState::default();
    while let Some(record) = stream.next().await? {
        digest.add(&record)?;
    }
    let actual = digest.envelope(source.envelope.binding.clone(), stream.cursor()?);
    if actual != source.envelope {
        return Err(Closed::SourceChanged);
    }
    Ok(())
}

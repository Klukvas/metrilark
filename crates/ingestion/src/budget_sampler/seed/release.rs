//! The cancel path of a held marker after CLOSED (2-03 handoff to 4-07).
//!
//! A hold stops the old source's sampler (`SeedPresent`). When the restore
//! closes before it reserves the target generation, the abandoned hold goes
//! and the marker the source was captured with comes back: the previous
//! verified seed (its `PriorSeed` record in the immutable source body), or
//! no seed fields at all for a raw source. After a reserve the target exists
//! and only the exact operation may continue; release is refused.
use super::stream::Replay;
use super::{
    ArtifactKind, Closed, HeldSource, Marker, Operation, Record, SeedControlPlane, SeedProducer,
    SeedSink, sql,
};

impl<S: SeedSink, C: SeedControlPlane> SeedProducer<S, C> {
    /// Exact retry: a hold that is already released answers `Ok`.
    pub async fn release_held(
        &mut self,
        operation: &Operation,
        held: &HeldSource,
    ) -> Result<(), Closed> {
        operation.require_seed()?;
        let source = self
            .slot(operation, ArtifactKind::SeedSource)
            .await?
            .ok_or(Closed::Partial)?;
        if source != held.source {
            return Err(Closed::Conflict);
        }
        self.check_source(operation, &source).await?;
        let prior = prior_marker(&mut self.sink, &source).await?;
        self.begin_write().await?;
        let result = async {
            let state = sql::state(&mut self.connection).await?;
            // Only until this operation reserves: `reserve_generation` moves
            // the meta off the source origin and names this operation. A
            // previous restore's id (every generation >= 2) does not block.
            let before_own_reserve = state.meta == operation.source.cp_cursor.origin
                && state.operation_id != Some(operation.operation_id);
            if !before_own_reserve {
                return Err(Closed::Provenance);
            }
            if state.phase.as_deref() != Some("held_old_source") {
                let released = match &prior {
                    None => state.phase.is_none(),
                    Some(marker) => state.marker.as_ref() == Some(marker),
                };
                return if released {
                    Ok(())
                } else {
                    Err(Closed::Conflict)
                };
            }
            sql::release(&mut self.connection, operation, &source, prior.as_ref()).await
        }
        .await;
        self.end_write(result).await
    }
}

/// The verified marker the source was captured under, from its own body.
async fn prior_marker(
    sink: &mut impl SeedSink,
    source: &super::Receipt,
) -> Result<Option<Marker>, Closed> {
    let mut replay = Replay::new(source.clone())?;
    let mut prior = None;
    let mut index = 0usize;
    while let Some(page) = replay.page(sink).await? {
        for record in page {
            match (index, record) {
                (0, Record::Source { .. }) => {}
                (0, _) => return Err(Closed::Partial),
                (1, Record::PriorSeed { marker, .. }) if marker.verified => prior = Some(marker),
                (_, Record::PriorSeed { .. }) => return Err(Closed::Provenance),
                _ => {}
            }
            index += 1;
        }
    }
    Ok(prior)
}

//! Session plumbing of the producer: marker readback, artifact slots and
//! the guarded write/read transaction ends on the leader connection.
use super::sql;
use super::{
    ArtifactKind, Closed, Marker, Operation, ReadRequest, Receipt, SeedControlPlane, SeedEvent,
    SeedProducer, SeedSink,
};

impl<S: SeedSink, C: SeedControlPlane> SeedProducer<S, C> {
    pub async fn read_verified(&mut self, operation: &Operation) -> Result<Marker, Closed> {
        operation.validate()?;
        // Both the global marker inventory and the current cursor must
        // describe the same committed journal state, including on retry.
        let result = async {
            sql::begin_read(&mut self.connection).await?;
            let state = sql::state(&mut self.connection).await?;
            committed_marker(operation, &state).cloned()
        }
        .await;
        let ended = self.end_read(result.is_ok()).await;
        let marker = result?;
        ended?;
        Ok(marker)
    }

    pub(super) fn target_state(operation: &Operation, state: &sql::State) -> Result<(), Closed> {
        if state.meta != operation.target
            || !state.active
            || state
                .operation_id
                .is_some_and(|op| op != operation.operation_id)
        {
            return Err(Closed::Provenance);
        }
        Ok(())
    }

    pub(super) async fn slot(
        &mut self,
        operation: &Operation,
        kind: ArtifactKind,
    ) -> Result<Option<Receipt>, Closed> {
        slot(&mut self.sink, operation, kind).await
    }

    pub(super) async fn begin_write(&mut self) -> Result<(), Closed> {
        super::super::transaction::begin_guarded(&mut self.connection, None)
            .await
            .map_err(|error| {
                if matches!(error, super::super::SamplerError::NotLeader) {
                    Closed::NotLeader
                } else {
                    Closed::Database
                }
            })
    }
    pub(super) async fn end_write<T>(&mut self, result: Result<T, Closed>) -> Result<T, Closed> {
        match result {
            Ok(value) => {
                super::super::sql::commit(&mut self.connection)
                    .await
                    .map_err(|_| Closed::Database)?;
                Ok(value)
            }
            Err(error) => {
                // The refusal's own reason wins; a failed ROLLBACK is an event.
                if let Err(failure) = super::super::sql::rollback(&mut self.connection).await {
                    (self.events)(rollback_failed(&failure));
                }
                Err(error)
            }
        }
    }
    pub(super) async fn end_read(&mut self, success: bool) -> Result<(), Closed> {
        if success {
            return super::super::sql::commit(&mut self.connection)
                .await
                .map_err(|_| Closed::Database);
        }
        super::super::sql::rollback(&mut self.connection)
            .await
            .map_err(|failure| {
                (self.events)(rollback_failed(&failure));
                Closed::Database
            })
    }
}

pub(super) async fn slot(
    sink: &mut impl SeedSink,
    operation: &Operation,
    kind: ArtifactKind,
) -> Result<Option<Receipt>, Closed> {
    let binding = operation.binding(kind);
    let page = sink
        .readback(&ReadRequest::Slot(binding.clone()), 0)
        .await?;
    match page {
        None => Ok(None),
        Some(page) if page.receipt.envelope.binding == binding => Ok(Some(page.receipt)),
        Some(_) => Err(Closed::Conflict),
    }
}

/// The closed event for a failed ROLLBACK: its SQLSTATE, never driver text.
pub(super) fn rollback_failed(failure: &sqlx::Error) -> SeedEvent {
    SeedEvent::RollbackFailed {
        sqlstate: super::super::error::sqlstate(failure),
    }
}

/// A sampler may advance after a successful seed. It cannot change
/// activation or regress behind the immutable cut that was applied.
pub(super) fn committed_marker<'a>(
    operation: &Operation,
    state: &'a sql::State,
) -> Result<&'a Marker, Closed> {
    committed_for(operation.operation_id, operation.target, state)
}

pub(super) fn committed_for(
    id: uuid::Uuid,
    target: super::Origin,
    state: &sql::State,
) -> Result<&Marker, Closed> {
    if id.is_nil() {
        return Err(Closed::Provenance);
    }
    let marker = state.marker.as_ref().ok_or(Closed::Partial)?;
    marker.cut.validate()?;
    state.cursor.validate()?;
    if state.meta != target
        || !state.active
        || state.operation_id != Some(id)
        || state.seeded_epoch != Some(target.epoch)
        || state.phase.as_deref() != Some("verified")
        || state.cursor.origin != target
        || marker.cut.origin != target
        || state.cursor.position < marker.cut.position
    {
        return Err(Closed::Provenance);
    }
    if marker.operation_id != id
        || marker.target != target
        || !marker.verified
        || marker.ledger_final_receipt_id.is_nil()
        || marker.source_sha256 == [0; 32]
        || marker.input_sha256 == [0; 32]
    {
        return Err(Closed::Conflict);
    }
    Ok(marker)
}

#[cfg(test)]
mod tests {
    use super::{SeedEvent, rollback_failed};
    use sqlx::Error;

    #[test]
    fn a_failed_rollback_is_an_error_event_without_driver_text() {
        let event = rollback_failed(&Error::Protocol("password=secret".into()));
        assert_eq!(event, SeedEvent::RollbackFailed { sqlstate: None });
        assert_eq!(event.level(), "error");
        assert_eq!(event.code(), "budget_sampler_seed_rollback_failed");
    }
}

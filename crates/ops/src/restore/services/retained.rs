//! Supervised capture for a retained first-generation interval.
//! Only the first session can ask the ledger worker for its certificate.
use super::{
    Activation, ArtifactKind, Challenge, Closed, ExposureSnapshot, HeldSource, Operation, Plan,
    SeedStore, Uuid, active_request, confirm_live_window, live_window, transport::RetainedHours,
};

pub(crate) fn status_pin(op: &Operation, journal: &ExposureSnapshot) -> Result<Uuid, Closed> {
    journal
        .check_operation(op)
        .map_err(|_| Closed::Provenance)?;
    if !op.unchanged_journal()?
        || journal.oldest.is_none()
        || journal.oldest > op.source.cp_cursor.position
        || op.source.cp_cursor.position > journal.frozen_cut.position
    {
        return Err(Closed::Coverage);
    }
    op.live_window_reference(journal.frozen_cut)?
        .ok_or(Closed::Coverage)
}

/// A new capture requires a prior pause commitment. The supervisor must
/// retain the returned pin independently before ordinary replay starts.
pub async fn capture_retained_source(
    store: &SeedStore,
    op: &Operation,
    journal: &ExposureSnapshot,
    pause: Uuid,
    source: Activation,
    confirm: Activation,
) -> Result<[u8; 32], Closed> {
    status_pin(op, journal)?;
    store.check_source_intent(op, pause)?;
    if store.source_plan(op)? != Plan::BeforeArchive {
        return Err(Closed::Conflict);
    }
    let binding = op.binding(ArtifactKind::SeedSource);
    let (held, seal) = Box::pin(store.capture_certified(op, || async {
        Challenge::Source {
            operation: Box::new(op.clone()),
        }
        .pair(source, &binding)
        .await
    }))
    .await?;
    if held.source.envelope.cursor != journal.frozen_cut {
        return Err(Closed::Coverage);
    }
    Box::pin(store.confirm_held(op, &held.source, |source| async {
        Challenge::Confirm {
            operation: Box::new(op.clone()),
            source: Box::new(source),
        }
        .one(confirm, &binding)
        .await
    }))
    .await?;
    let verified = retained_pin(store, op, journal, pause)?;
    if verified.seal != seal || store.read_certified(op)? != (held, seal) {
        return Err(Closed::Conflict);
    }
    Ok(verified.pin)
}

/// Reopen immutable bodies around a fresh sampler confirmation. This path
/// never creates a window or contacts the ledger writer.
pub async fn reopen_retained_source(
    store: &SeedStore,
    op: &Operation,
    journal: &ExposureSnapshot,
    pause: Uuid,
    expected: [u8; 32],
    confirm: Activation,
) -> Result<HeldSource, Closed> {
    let status = status_pin(op, journal)?;
    let window = live_window::baseline_check(store, op, status)?.expected();
    let request = active_request(&op.binding(ArtifactKind::SeedSource));
    let read = || RetainedHours::reopen(store, op, pause, journal, &request, &window, expected);
    let source = read()?;
    Box::pin(confirm_live_window(store, op, status, &window, confirm)).await?;
    if read()? != source {
        return Err(Closed::Conflict);
    }
    Ok(source)
}

pub(in crate::restore) fn retained_pin(
    store: &SeedStore,
    op: &Operation,
    journal: &ExposureSnapshot,
    pause: Uuid,
) -> Result<RetainedHours, Closed> {
    let status = status_pin(op, journal)?;
    let window = live_window::baseline_check(store, op, status)?.expected();
    RetainedHours::read(
        store,
        op,
        pause,
        journal,
        &active_request(&op.binding(ArtifactKind::SeedSource)),
        &window,
    )
}

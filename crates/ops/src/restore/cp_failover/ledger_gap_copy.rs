//! Pin the independently selected ledger interval before asking for a
//! worker inventory or any daily archive object. No object I/O under lock.
use super::{
    CLOSED, Deserialize, Digest, Event, Failover, FailoverError, Inventory, LedgerPin,
    LiveCheckpoint, Locked, Operation, Pins, REFUSED, Reservation, Run, Saved, Serialize, Sha256,
    Stage, Uuid, audit, collect, progress, registered,
};
use crate::backup::ledger::LedgerCopy;
use crate::host::cut_store::selection::wire::ReadbackPin;
use chrono::NaiveDate;
use std::collections::BTreeMap;

#[derive(Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    operation_id: Uuid,
    pause: Uuid,
    applied: Uuid,
    prior: [u8; 32],
    ledger: LedgerPin,
    choice: [u8; 32],
    days: [u8; 32],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    readback: Option<ReadbackPin>,
}

/// The readback, range and file inventory are recovered from the same
/// selection as the worker receipt. They cannot be supplied at step 11.
#[derive(PartialEq, Eq)]
pub(in crate::restore::cp_failover::ledger_gap) struct WorkerSelection {
    pub(in crate::restore::cp_failover::ledger_gap) pin: ReadbackPin,
    ledger: LedgerPin,
    days: [u8; 32],
}

impl WorkerSelection {
    pub(in crate::restore::cp_failover::ledger_gap) fn ledger_pin(&self) -> &LedgerPin {
        &self.ledger
    }

    pub(in crate::restore::cp_failover::ledger_gap) fn check(
        &self,
        copy: &LedgerCopy,
        op: &Operation,
    ) -> Result<(), FailoverError> {
        if copy.pin() != &self.ledger
            || days(&collect::digests(copy))? != self.days
            || !copy.matches_origin(
                op.target.dataset_id,
                op.target.activation_id,
                op.target.epoch,
            )
        {
            return Err(REFUSED);
        }
        Ok(())
    }
}

fn digest<T: Serialize>(tag: &[u8], value: &T) -> Result<[u8; 32], FailoverError> {
    let mut sha = Sha256::new().chain_update(tag);
    serde_json::to_writer(&mut sha, value).map_err(|_| REFUSED)?;
    Ok(sha.finalize().into())
}

pub(super) fn prior(locked: &Locked) -> Result<[u8; 32], FailoverError> {
    stage_digest(
        locked.opened.ok_or(REFUSED)?,
        locked.captured,
        &locked.stages,
    )
}

fn stage_digest(
    opened: Uuid,
    captured: Option<Uuid>,
    stages: &[Stage],
) -> Result<[u8; 32], FailoverError> {
    digest(b"metrilark-hours-prior-v1\0", &(opened, captured, stages))
}

fn days(list: &BTreeMap<NaiveDate, [u8; 32]>) -> Result<[u8; 32], FailoverError> {
    digest(b"metrilark-backup-days-v1\0", list)
}

async fn selected(locked: &mut Locked) -> Result<Option<(Uuid, Selection)>, FailoverError> {
    let pause = locked.pause;
    let id = locked.operation_id;
    let rows=sqlx::query!("/*cp:restore_hours_copy*/ SELECT id,details FROM public.operator_event WHERE action='restore.run' AND details->>'step'='9.archive' AND (id>$1 OR details->'result'->>'operation_id'=$2) ORDER BY id LIMIT 2",pause,id.to_string()).fetch_all(&mut *locked.tx).await?;
    if rows.is_empty() {
        return Ok(None);
    }
    let [row] = rows.as_slice() else {
        return Err(REFUSED);
    };
    let saved: Selection =
        serde_json::from_value(row.details["result"].clone()).map_err(|_| REFUSED)?;
    if saved.operation_id != id
        || saved.pause != pause
        || Some(saved.choice) != locked.live_ledger
        || Some(saved.applied) != locked.applied
        || row.id <= saved.applied
        || saved.prior != prior(locked)?
        || row.details != serde_json::json!({"step":"9.archive","result":saved})
    {
        return Err(REFUSED);
    }
    Ok(Some((row.id, saved)))
}

/// Anchor a single read-only comparison across the operator's fresh
/// database transactions. A partial pair or an older selection without a
/// registered cut receipt cannot be used to bootstrap a restart.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Restart {
    pub pin: ReadbackPin,
    pub cut: [u8; 32],
    binding: [u8; 32],
}

pub(super) async fn restart(locked: &mut Locked) -> Result<Restart, FailoverError> {
    let choice = selected(locked).await?.ok_or(CLOSED)?;
    let rows = progress(locked).await?;
    let [first, second] = rows.as_slice() else {
        return Err(CLOSED);
    };
    if first.id <= choice.0
        || second.id <= first.id
        || !matches!(locked.stages.last(), Some(Stage::Applied { .. }))
    {
        return Err(REFUSED);
    }
    validate_pair(locked.operation_id, &choice, first, second)?;
    let cut = locked.registered_cut.ok_or(REFUSED)?;
    let pin = choice.1.readback.ok_or(CLOSED)?;
    let binding = digest(
        b"metrilark-hours-restart-v1\0",
        &(
            cut,
            locked.live_volume.ok_or(REFUSED)?,
            &choice,
            first.id,
            &first.details,
            second.id,
            &second.details,
        ),
    )?;
    Ok(Restart { pin, cut, binding })
}

/// The origin's readback and the selection's must be the same pin both
/// ways: an origin without one cannot vouch for a selection that has one.
fn same_readback(origin: Option<ReadbackPin>, selection: Option<ReadbackPin>) -> bool {
    origin == selection
}

// Validate the historical association only. Current host state and usage
// evidence still need independent comparison before a ledger verdict.
pub(in crate::restore::cp_failover) async fn audit_pair<'a>(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    pause: Uuid,
    earlier: impl Iterator<Item = (Uuid, &'a serde_json::Value)>,
    operation: Uuid,
    selection: (Uuid, &serde_json::Value),
    first: (Uuid, &serde_json::Value),
    second: (Uuid, &serde_json::Value),
) -> Result<Box<super::super::WorkerAnchor>, FailoverError> {
    let saved: Selection =
        serde_json::from_value(selection.1["result"].clone()).map_err(|_| REFUSED)?;
    // The selection's prior hash was made before the hourly request.
    // Reconstruct it from all four typed stages, including the captured
    // event id. A valid final row alone cannot identify the original cut.
    let mut ids = Vec::new();
    let mut stages = Vec::new();
    for (id, details) in earlier {
        let entry: super::super::Entry =
            serde_json::from_value(details["result"].clone()).map_err(|_| REFUSED)?;
        if entry.pause != pause
            || entry.operation_id != operation
            || ids.len() >= 4
            || *details != serde_json::json!({"step":"9","result":entry})
        {
            return Err(REFUSED);
        }
        ids.push(id);
        stages.push(entry.stage);
    }
    let [
        Stage::Before {
            source,
            live: Some(op),
            origin: Some(origin),
            window: Some(held),
            ..
        },
        Stage::Loaded { .. },
        Stage::Captured { .. },
        Stage::Applied { .. },
    ] = stages.as_slice()
    else {
        return Err(REFUSED);
    };
    let [opened, _, captured, applied] = ids[..] else {
        return Err(REFUSED);
    };
    let ready = Locked::audit_origin(tx, pause, operation, opened, op.source.frozen_cut).await?;
    if ready.pin != *origin
        || ready.observed.cursor != op.source.cp_cursor
        || ready.observed.gap != Some(source.id)
        || ready.observed.ledger != Some(saved.choice)
        || !same_readback(ready.readback, saved.readback)
        || ready.observed.registered_cut.is_none()
        || saved.prior != stage_digest(opened, Some(captured), &stages)?
        || op.operation_id != operation
        || saved.operation_id != operation
        || saved.pause != pause
        || saved.applied != applied
        || applied >= selection.0
        || selection.0 >= first.0
        || first.0 >= second.0
        || *selection.1 != serde_json::json!({"step":"9.archive","result":saved})
    {
        return Err(REFUSED);
    }
    let event = |(id, details): (Uuid, &serde_json::Value)| Event {
        id,
        details: details.clone(),
    };
    let copy = WorkerSelection {
        pin: saved.readback.ok_or(REFUSED)?,
        ledger: saved.ledger.clone(),
        days: saved.days,
    };
    let ConfirmedPair {
        checkpoint,
        pins,
        organizations,
    } = validate_pair(
        operation,
        &(selection.0, saved),
        &event(first),
        &event(second),
    )?;
    let status = held.status.ok_or(REFUSED)?;
    let prior = LiveCheckpoint::resume(
        checkpoint.checkpoint.as_bytes(),
        checkpoint.pin,
        op,
        *source,
        status,
        pins.scope,
    )
    .map_err(|_| REFUSED)?;
    Ok(Box::new(super::super::WorkerAnchor {
        pause,
        operation: (**op).clone(),
        observed: ready.observed,
        hours: Box::new(super::RegisteredHours {
            prior,
            status,
            exposure: *source,
            scope: pins.scope,
            manifest: pins.manifest,
        }),
        organizations,
        copy,
    }))
}

struct ConfirmedPair {
    checkpoint: Saved,
    pins: Pins,
    organizations: [u8; 32],
}

fn validate_pair(
    id: Uuid,
    chosen: &(Uuid, Selection),
    first: &Event,
    second: &Event,
) -> Result<ConfirmedPair, FailoverError> {
    let reservation: Reservation =
        serde_json::from_value(first.details["result"].clone()).map_err(|_| REFUSED)?;
    let saved: Saved =
        serde_json::from_value(second.details["result"].clone()).map_err(|_| REFUSED)?;
    if reservation.archive != Some(digest(b"metrilark-backup-selection-v1\0", chosen)?)
        || first.details != serde_json::json!({"step":"9.hours","result":reservation})
        || second.details != serde_json::json!({"step":"9.hours","result":saved})
        || reservation.pause != chosen.1.pause
        || reservation.applied != chosen.1.applied
        || reservation.prior != chosen.1.prior
        || reservation.operation_id != id
        || saved.operation_id != id
        || saved.reservation != first.id
        || saved.reservation_digest != reservation.digest(saved.observed)?
    {
        return Err(REFUSED);
    }
    let pins = reservation.pins(saved.observed)?;
    Ok(ConfirmedPair {
        checkpoint: saved,
        pins,
        organizations: reservation.organizations,
    })
}

impl Failover {
    async fn archive_for_read(
        &self,
        id: Uuid,
        copy: Option<&LedgerCopy>,
        pair: Option<registered::Pair<'_>>,
    ) -> Result<(Uuid, Selection), FailoverError> {
        let mut locked = Box::pin(Locked::read_locked(self, id, false, true)).await?;
        let chosen = selected(&mut locked).await?.ok_or(CLOSED)?;
        if let Some(p) = pair {
            p.check_pin(chosen.1.readback)?;
        }
        let [
            Stage::Before {
                live: Some(op),
                window: Some(_),
                ..
            },
            _,
            _,
            Stage::Applied { .. },
        ] = locked.stages.as_slice()
        else {
            return Err(REFUSED);
        };
        let origin = op.target;
        if op.operation_id != id
            || copy.is_some_and(|c| {
                !c.matches_origin(origin.dataset_id, origin.activation_id, origin.epoch)
            })
        {
            return Err(REFUSED);
        }
        let rows = progress(&mut locked).await?;
        match rows.as_slice() {
            [] => {}
            [first, second] if first.id > chosen.0 && second.id > first.id => {
                validate_pair(id, &chosen, first, second)?;
            }
            _ => return Err(CLOSED),
        }
        Box::pin(registered::commit(locked, pair)).await?;
        Ok(chosen)
    }

    /// Reopen the precise copy without listing the bucket, changing the
    /// original restore time or taking a database lock across object I/O.
    /// This does not attest the pair or permit a second worker capture.
    pub async fn reopen_live_archive(
        &self,
        id: Uuid,
        evidence: &(
             impl metrilark_storage::backup_store::ManifestHistory
             + metrilark_storage::backup_store::ManifestSink
         ),
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<LedgerCopy, FailoverError> {
        Box::pin(self.reopen_archive(id, evidence, now, None, None)).await
    }

    pub(super) async fn reopen_archive(
        &self,
        id: Uuid,
        evidence: &(
             impl metrilark_storage::backup_store::ManifestHistory
             + metrilark_storage::backup_store::ManifestSink
         ),
        now: chrono::DateTime<chrono::Utc>,
        versions: Option<&dyn metrilark_storage::backup_store::VersionedSource>,
        pair: Option<registered::Pair<'_>>,
    ) -> Result<LedgerCopy, FailoverError> {
        let chosen = Box::pin(self.archive_for_read(id, None, pair)).await?;
        let bound = &chosen.1.ledger;
        let plan = crate::backup::plan::Plan {
            at: bound.at,
            pg: None,
            ch: None,
            ledger: Some(bound.point.clone()),
        };
        let copy = LedgerCopy::read(evidence, &plan, now)
            .await
            .map_err(|_| CLOSED)?;
        match (pair, versions) {
            (Some(_), Some(source)) => copy.verify_versions(source).await.map_err(|_| CLOSED)?,
            (None, None) => {}
            _ => return Err(REFUSED),
        }
        if copy.pin() != bound
            || days(
                &copy
                    .days()
                    .iter()
                    .map(|(day, item)| (*day, item.object.1))
                    .collect(),
            )? != chosen.1.days
            || Box::pin(self.archive_for_read(id, Some(&copy), pair)).await? != chosen
        {
            return Err(REFUSED);
        }
        Ok(copy)
    }

    /// Called only with a checked original backup, never with preview dates.
    pub async fn pin_live_archive(
        &self,
        id: Uuid,
        chosen: &crate::host::cut_store::selection::Retained,
    ) -> Result<(), FailoverError> {
        Box::pin(self.pin_archive(id, chosen, None)).await
    }

    pub(super) async fn pin_archive(
        &self,
        id: Uuid,
        chosen: &crate::host::cut_store::selection::Retained,
        pair: Option<registered::Pair<'_>>,
    ) -> Result<(), FailoverError> {
        if chosen.registered() != pair.is_some() {
            return Err(REFUSED);
        }
        let choice = chosen.confirm(id).map_err(|_| REFUSED)?;
        let copy = chosen.copy();
        let mut locked = Box::pin(Locked::read_locked(self, id, false, true)).await?;
        let pin = pair.map(|p| p.initial_pin()).transpose()?;
        Box::pin(record_selection(&mut locked, choice, copy, pin)).await?;
        Box::pin(registered::commit(locked, pair)).await
    }
}

async fn record_selection(
    locked: &mut Locked,
    choice: [u8; 32],
    copy: &LedgerCopy,
    readback: Option<ReadbackPin>,
) -> Result<(), FailoverError> {
    let id = locked.operation_id;
    let [
        Stage::Before {
            live: Some(op),
            window: Some(_),
            ..
        },
        _,
        _,
        Stage::Applied { .. },
    ] = locked.stages.as_slice()
    else {
        return Err(REFUSED);
    };
    let origin = op.target;
    if op.operation_id != id
        || locked.live_ledger != Some(choice)
        || !copy.matches_origin(origin.dataset_id, origin.activation_id, origin.epoch)
    {
        return Err(REFUSED);
    }
    let record = Selection {
        operation_id: id,
        pause: locked.pause,
        applied: locked.applied.ok_or(REFUSED)?,
        prior: prior(locked)?,
        ledger: copy.pin().clone(),
        choice,
        readback,
        days: days(
            &copy
                .days()
                .iter()
                .map(|(day, item)| (*day, item.object.1))
                .collect(),
        )?,
    };
    let hours = progress(locked).await?;
    match selected(locked).await? {
        Some((key, saved)) if saved == record && hours.first().is_none_or(|r| r.id > key) => {}
        None if hours.is_empty() => {
            audit::step_event(
                &mut locked.tx,
                Run::Restore,
                "9.archive",
                serde_json::json!(record),
            )
            .await?;
        }
        _ => return Err(REFUSED),
    }
    Ok(())
}

#[derive(PartialEq, Eq)]
struct ArchiveState {
    pause: Uuid,
    applied: Uuid,
    prior: [u8; 32],
    ready: super::super::origin::Ready,
    pin: ReadbackPin,
    selection: Option<(Uuid, Selection)>,
}

impl ArchiveState {
    async fn before_hours(locked: &mut Locked) -> Result<Self, FailoverError> {
        if !progress(locked).await?.is_empty() {
            return Err(REFUSED);
        }
        Self::read(locked).await
    }

    async fn read(locked: &mut Locked) -> Result<Self, FailoverError> {
        let (ready, pin) = Box::pin(locked.completed_registration()).await?;
        Ok(Self {
            pause: locked.pause,
            applied: locked.applied.ok_or(REFUSED)?,
            prior: prior(locked)?,
            ready,
            pin,
            selection: selected(locked).await?,
        })
    }
}

/// Keep the same selection event, replay and registration across object
/// reads, the first reservation, the worker call and final publication.
pub(super) struct Collection {
    state: ArchiveState,
    pub cut: [u8; 32],
}

impl Collection {
    pub async fn new(locked: &mut Locked) -> Result<Self, FailoverError> {
        let state = ArchiveState::before_hours(locked).await?;
        let (_, selected) = state.selection.as_ref().ok_or(REFUSED)?;
        if selected.readback != Some(state.pin) {
            return Err(REFUSED);
        }
        Ok(Self {
            state,
            cut: locked.registered_cut.ok_or(REFUSED)?,
        })
    }

    pub fn pin(&self) -> ReadbackPin {
        self.state.pin
    }

    pub async fn confirm(&self, locked: &mut Locked) -> Result<(), FailoverError> {
        if locked.registered_cut != Some(self.cut)
            || ArchiveState::read(locked).await? != self.state
        {
            return Err(REFUSED);
        }
        Ok(())
    }
}

impl Failover {
    /// Record the choice already made at step seven, before any hourly
    /// reservation. Neither a catalog lookup nor a new selection is allowed.
    pub async fn record_registered_archive(
        &self,
        id: Uuid,
        sources: &super::super::RegisteredArchive<
            '_,
            impl metrilark_storage::backup_store::ManifestHistory
            + metrilark_storage::backup_store::ManifestSink,
        >,
    ) -> Result<(), FailoverError> {
        if self.pool.connect_options().get_username() != "cp_failover" {
            return Err(REFUSED);
        }
        let mut locked = Box::pin(Locked::read_locked(self, id, false, true)).await?;
        let initial = Box::pin(ArchiveState::before_hours(&mut locked)).await?;
        let choice = locked.live_ledger.ok_or(REFUSED)?;
        let cut = locked.registered_cut.ok_or(REFUSED)?;
        locked.tx.rollback().await?;
        let read = Box::pin(crate::host::cut_store::selection::wire::RemoteRead::open(
            sources.nodes,
            id,
            Some(choice),
            sources.evidence,
            sources.versions,
            sources.archive,
        ))
        .await
        .map_err(|_| CLOSED)?;
        let mut locked = Box::pin(Locked::read_locked(self, id, false, true)).await?;
        let locks = Box::pin(read.lock_comparison(id, initial.pin, cut))
            .await
            .map_err(|_| CLOSED)?;
        Box::pin(super::super::guard::held(locks, None, async |_| {
            if Box::pin(ArchiveState::before_hours(&mut locked)).await? != initial
                || locked.registered_cut != Some(cut)
                || read.binding(id).map_err(|_| CLOSED)? != choice
            {
                return Err(REFUSED);
            }
            Box::pin(record_selection(
                &mut locked,
                choice,
                read.copy(),
                Some(initial.pin),
            ))
            .await?;
            Ok((locked, ()))
        }))
        .await
    }
}

pub(super) async fn check(
    locked: &mut Locked,
    expected: Option<&LedgerPin>,
    input: Option<&Inventory>,
    reserved: Option<Uuid>,
    collect: Option<&LedgerCopy>,
    pair: Option<registered::Pair<'_>>,
) -> Result<Option<([u8; 32], LedgerPin)>, FailoverError> {
    let Some((id, saved)) = selected(locked).await? else {
        // A standalone pair can still be inspected but cannot confirm a
        // comparison or silently upgrade to a selected archive after the fact.
        return if expected.is_none() && locked.live_ledger.is_none() {
            Ok(None)
        } else {
            Err(CLOSED)
        };
    };
    if let Some(p) = pair {
        p.check_pin(saved.readback)?;
    }
    if reserved.is_some_and(|r| r <= id) || expected.is_some_and(|pin| pin != &saved.ledger) {
        return Err(REFUSED);
    }
    if let Some(input) = input
        && ((input.archive_from, input.archive_through)
            != (saved.ledger.from, saved.ledger.through)
            || days(&input.archive_digests)? != saved.days)
    {
        return Err(REFUSED);
    }
    if let Some(copy) = collect
        && (copy.pin() != &saved.ledger || days(&collect::digests(copy))? != saved.days)
    {
        return Err(REFUSED);
    }
    let hash = digest(b"metrilark-backup-selection-v1\0", &(id, &saved))?;
    Ok(Some((hash, saved.ledger)))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]

    use super::{ReadbackPin, same_readback};

    fn pin(byte: u8) -> ReadbackPin {
        let receipt = [byte; 32];
        serde_json::from_value(serde_json::json!({"receipt": receipt, "bytes": 7})).expect("pin")
    }

    #[test]
    fn the_readback_pin_matches_in_both_directions() {
        assert!(same_readback(Some(pin(1)), Some(pin(1))));
        assert!(same_readback(None, None));
        assert!(!same_readback(None, Some(pin(1))));
        assert!(!same_readback(Some(pin(1)), None));
        assert!(!same_readback(Some(pin(1)), Some(pin(2))));
    }
}

//! Authorize one new inventory from the selected copy and the locked
//! organization list. An unanswered reservation can never be adopted.
use super::{
    ArchivePlan, CLOSED, Endpoint, Failover, FailoverError, HoursJob, LedgerCopy, LiveCheckpoint,
    Pins, REFUSED, Review, Run, Saved, Uuid, audit, progress, registered,
};
use crate::restore::services::inventory::Order;
use chrono::NaiveDate;
use std::collections::BTreeMap;

pub(super) fn digests(copy: &LedgerCopy) -> BTreeMap<NaiveDate, [u8; 32]> {
    copy.days()
        .iter()
        .map(|(day, item)| (*day, item.object.1))
        .collect()
}

impl Failover {
    /// Capture evidence, not an archive or analytics verdict. The caller
    /// must still run compare_live_hours_on with independent readers.
    /// This method is deliberately first-use only, even after success.
    pub async fn collect_live_hours_on(
        &self,
        id: Uuid,
        plan: Option<&ArchivePlan>,
        copy: &LedgerCopy,
        endpoint: Endpoint<'_>,
    ) -> Result<LiveCheckpoint, FailoverError> {
        Box::pin(self.collect_hours(id, plan, copy, endpoint, None)).await
    }

    pub(super) async fn collect_hours(
        &self,
        id: Uuid,
        plan: Option<&ArchivePlan>,
        copy: &LedgerCopy,
        endpoint: Endpoint<'_>,
        pair: Option<registered::Pair<'_>>,
    ) -> Result<LiveCheckpoint, FailoverError> {
        let inspect = async || {
            Box::pin(Review::inspect(
                self,
                id,
                plan,
                None,
                Some(copy.pin()),
                Some(copy),
                pair,
            ))
            .await
        };
        let mut first = Box::pin(inspect()).await?;
        let archive = digests(copy);
        let target = first.source.operation.target;
        if first.reserved.is_some()
            || !copy.matches_origin(target.dataset_id, target.activation_id, target.epoch)
            || plan.is_some_and(|p| {
                p.days
                    .iter()
                    .any(|d| archive.get(&d.day) != Some(&d.sha256))
            })
        {
            return Err(REFUSED);
        }
        audit::step_event(
            &mut first.locked.tx,
            Run::Restore,
            "9.hours",
            serde_json::json!(first.context),
        )
        .await?;
        let reservation = match progress(&mut first.locked).await?.as_slice() {
            [row] => row.id,
            _ => return Err(REFUSED),
        };
        Box::pin(registered::commit(first.locked, pair)).await?;
        let prior = Box::pin(inspect()).await?;
        if prior.reserved != Some(reservation)
            || prior.context != first.context
            || prior.source != first.source
            || prior.members != first.members
        {
            return Err(REFUSED);
        }
        Box::pin(registered::commit(prior.locked, pair)).await?;
        let order = Order {
            reservation,
            archive,
            organizations: prior.members,
        };
        // Every database lock has been released before contacting the node.
        let (checkpoint, scope, manifest) =
            Box::pin(HoursJob::collect_on(&prior.source, order, endpoint))
                .await
                .map_err(|_| CLOSED)?;
        let observed = Some(Pins { scope, manifest });
        let (bytes, pin) = checkpoint.encode().map_err(|_| REFUSED)?;
        let saved = Saved {
            operation_id: id,
            reservation,
            reservation_digest: first.context.digest(observed)?,
            observed,
            pin,
            checkpoint: String::from_utf8(bytes).map_err(|_| REFUSED)?,
        };
        let mut after = Box::pin(inspect()).await?;
        if after.context != first.context
            || after.reserved != Some(reservation)
            || after.members != first.members
            || after.source != first.source
        {
            return Err(REFUSED);
        }
        after.source.scope = scope;
        let exact = after.source.validate(&saved)?;
        if exact != checkpoint {
            return Err(REFUSED);
        }
        audit::step_event(
            &mut after.locked.tx,
            Run::Restore,
            "9.hours",
            serde_json::json!(saved),
        )
        .await?;
        Box::pin(registered::commit(after.locked, pair)).await?;
        Ok(exact)
    }
}

#[cfg(test)]
#[path = "ledger_gap_collect_tests.rs"]
mod tests;

//! Private audit of a single hourly pair, after step 9 and worker replay.
//! Nothing here admits writers, releases a pause, or marks step 15 passed.
//! A committed reservation without a reply is deliberately not retryable.
use super::{
    ArchivePlan, CLOSED, Failover, FailoverError, Locked, Operation, REFUSED, ReceiptRef, Run,
    Stage, Uuid, archive, audit,
};
#[path = "ledger_gap_collect.rs"]
mod collect;
#[path = "ledger_gap_copy.rs"]
mod copy;
pub(super) use copy::WorkerSelection;
pub(in crate::restore::cp_failover) use copy::audit_pair;
#[path = "ledger_gap_registered.rs"]
mod registered;
use crate::backup::ledger::{LedgerCopy, LedgerPin};
use crate::host::recovery::{Endpoint, HoursJob};
use crate::restore::verify::ledger::transport::{Inventory, LiveCheckpoint};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::Acquire;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct HoursSource {
    pub volume: Uuid,
    pub operation: Operation,
    pub exposure: ReceiptRef,
    pub status: Uuid,
    pub scope: [u8; 32],
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Reservation {
    operation_id: Uuid,
    pause: Uuid,
    applied: Uuid,
    prior: [u8; 32],
    archive: Option<[u8; 32]>,
    manifest: Option<[u8; 32]>,
    organizations: [u8; 32],
    scope: Option<[u8; 32]>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pins {
    manifest: [u8; 32],
    scope: [u8; 32],
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    operation_id: Uuid,
    reservation: Uuid,
    reservation_digest: [u8; 32],
    pin: ReceiptRef,
    checkpoint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    observed: Option<Pins>,
}

impl Reservation {
    fn digest(&self, observed: Option<Pins>) -> Result<[u8; 32], FailoverError> {
        self.pins(observed)?;
        let mut hash = Sha256::new().chain_update(b"metrilark-hours-reservation-v1\0");
        serde_json::to_writer(&mut hash, self).map_err(|_| REFUSED)?;
        if let Some(pins) = observed {
            hash.update(b"\0metrilark-worker-pins-v1\0");
            serde_json::to_writer(&mut hash, &pins).map_err(|_| REFUSED)?;
        }
        Ok(hash.finalize().into())
    }

    fn pins(&self, observed: Option<Pins>) -> Result<Pins, FailoverError> {
        let pins = match (self.manifest, self.scope, observed) {
            (Some(manifest), Some(scope), None) => Pins { manifest, scope },
            (None, None, Some(pins)) if self.archive.is_some() => pins,
            _ => return Err(REFUSED),
        };
        if pins.scope == [0; 32] || pins.manifest == [0; 32] {
            return Err(REFUSED);
        }
        Ok(pins)
    }
}

/// Include even organizations without projects or recent usage. The
/// ledger worker does not need a grant on the organization table.
pub(super) async fn organizations<'c, A>(
    conn: A,
) -> Result<std::collections::BTreeSet<Uuid>, FailoverError>
where
    A: Acquire<'c, Database = sqlx::Postgres>,
{
    let mut conn = conn.acquire().await.map_err(|_| CLOSED)?;
    let ids = sqlx::query!("/*cp:restore_hours_organizations*/ SELECT id FROM public.organization WHERE id IS NOT NULL LIMIT 100001").fetch_all(&mut *conn).await.map_err(|_| CLOSED)?;
    if ids.is_empty() || ids.len() > 100_000 || ids.iter().any(|r| r.id.is_nil()) {
        return Err(REFUSED);
    }
    Ok(ids.into_iter().map(|r| r.id).collect())
}

impl Failover {
    /// The order and domain are part of the step 9 reservation format.
    pub(crate) fn organization_digest(members: &std::collections::BTreeSet<Uuid>) -> [u8; 32] {
        let mut hash = Sha256::new().chain_update(b"metrilark-hours-organizations-v1\0");
        for member in members {
            hash.update(member.as_bytes());
        }
        hash.finalize().into()
    }

    pub async fn restore_organizations(
        &self,
    ) -> Result<std::collections::BTreeSet<Uuid>, FailoverError> {
        if self.run != Run::Restore {
            return Err(REFUSED);
        }
        let mut conn = self.pool.acquire().await.map_err(|_| CLOSED)?;
        organizations(&mut conn).await
    }
}

struct Event {
    id: Uuid,
    details: serde_json::Value,
}

async fn progress(locked: &mut Locked) -> Result<Vec<Event>, FailoverError> {
    let id = locked.operation_id;
    let pause = locked.pause;
    let rows = sqlx::query!("/*cp:restore_hours_progress*/ SELECT id,details FROM public.operator_event WHERE action='restore.run' AND details->>'step'='9.hours' AND (id>$1 OR details->'result'->>'operation_id'=$2) ORDER BY id LIMIT 3",pause,id.to_string()).fetch_all(&mut *locked.tx).await?;
    Ok(rows
        .into_iter()
        .map(|r| Event {
            id: r.id,
            details: r.details,
        })
        .collect())
}

struct Review {
    members: std::collections::BTreeSet<Uuid>,
    manifest: Option<[u8; 32]>,
    copy: Option<LedgerPin>,
    locked: Locked,
    context: Reservation,
    source: HoursSource,
    reserved: Option<Uuid>,
    completed: Option<LiveCheckpoint>,
    completion_id: Option<Uuid>,
}

impl Review {
    async fn read(
        cp: &Failover,
        id: Uuid,
        plan: Option<&ArchivePlan>,
        input: Option<&Inventory>,
        expected: Option<&LedgerPin>,
    ) -> Result<Self, FailoverError> {
        Box::pin(Self::inspect(cp, id, plan, input, expected, None, None)).await
    }

    async fn inspect(
        cp: &Failover,
        id: Uuid,
        plan: Option<&ArchivePlan>,
        input: Option<&Inventory>,
        expected: Option<&LedgerPin>,
        collect: Option<&LedgerCopy>,
        pair: Option<registered::Pair<'_>>,
    ) -> Result<Self, FailoverError> {
        let mut locked = Box::pin(Locked::read_locked(cp, id, false, true)).await?;
        registered::check(&locked, pair)?;
        let members = organizations(&mut locked.tx).await?;
        if input.is_some_and(|input| {
            input.organizations != members
                || plan.is_some_and(|p| {
                    p.days
                        .iter()
                        .any(|d| input.archive_digests.get(&d.day) != Some(&d.sha256))
                })
        }) {
            return Err(REFUSED);
        }
        let [
            Stage::Before {
                source,
                inventory,
                live: Some(op),
                window: Some(held),
                ..
            },
            loaded,
            _,
            Stage::Applied { .. },
        ] = locked.stages.as_slice()
        else {
            return Err(REFUSED);
        };
        let pause = locked.pause;
        let applied = locked.applied.ok_or(REFUSED)?;
        let opened = locked.opened.ok_or(REFUSED)?;
        if archive::replay_inventory(*source, plan)? != *inventory || op.operation_id != id {
            return Err(REFUSED);
        }
        let actual = archive::history(&mut locked.tx, opened, plan).await?;
        if archive::loaded(*inventory, plan, &actual)? != *loaded {
            return Err(REFUSED);
        }
        let live_op = (**op).clone();
        let exposure = *source;
        let status = held.status.ok_or(REFUSED)?;
        let rows = progress(&mut locked).await?;
        let reserved = rows.first().map(|r| r.id);
        let selected = copy::check(&mut locked, expected, input, reserved, collect, pair).await?;
        // A selected archive requires an authenticated worker on first
        // capture. No operator-provided rows can initialize this path.
        if collect.is_some() && (input.is_some() || selected.is_none() || rows.len() > 1)
            || collect.is_none() && rows.len() != 2 && (input.is_none() || selected.is_some())
        {
            return Err(CLOSED);
        }
        let mut source = HoursSource {
            volume: locked.live_volume.ok_or(REFUSED)?,
            operation: live_op,
            exposure,
            status,
            scope: [0; 32],
        };
        let direct = if let Some(input) = input {
            source.scope = input.scope_pin;
            let manifest = HoursJob::new(&source, input, None)
                .and_then(|job| job.manifest_pin())
                .map_err(|_| REFUSED)?;
            Some(Pins {
                manifest,
                scope: input.scope_pin,
            })
        } else {
            None
        };
        let (manifest, scope) = if collect.is_some() {
            (None, None)
        } else if rows.len() == 2 {
            let saved = serde_json::from_value::<Reservation>(rows[0].details["result"].clone())
                .map_err(|_| REFUSED)?;
            (saved.manifest, saved.scope)
        } else {
            let pins = direct.ok_or(REFUSED)?;
            (Some(pins.manifest), Some(pins.scope))
        };
        let context = Reservation {
            operation_id: id,
            pause,
            applied,
            prior: copy::prior(&locked)?,
            archive: selected.as_ref().map(|(hash, _)| *hash),
            organizations: Failover::organization_digest(&members),
            manifest,
            scope,
        };
        let mut manifest = manifest;
        if rows.len() > 2
            || rows.first().is_some_and(|r| {
                r.id <= applied
                    || r.details != serde_json::json!({"step":"9.hours","result":context})
            })
        {
            return Err(REFUSED);
        }
        let completed = if let Some(row) = rows.get(1) {
            let saved: Saved =
                serde_json::from_value(row.details["result"].clone()).map_err(|_| REFUSED)?;
            if saved.operation_id != id
                || saved.reservation_digest != context.digest(saved.observed)?
                || Some(saved.reservation) != reserved
                || row.id <= saved.reservation
                || row.details != serde_json::json!({"step":"9.hours","result":saved})
            {
                return Err(REFUSED);
            }
            let pins = context.pins(saved.observed)?;
            if direct.is_some_and(|expected| expected != pins) {
                return Err(REFUSED);
            }
            manifest = Some(pins.manifest);
            source.scope = pins.scope;
            Some(source.validate(&saved)?)
        } else {
            None
        };
        Ok(Self {
            locked,
            members,
            manifest,
            copy: selected.map(|(_, copy)| copy),
            context,
            source,
            reserved,
            completed,
            completion_id: rows.get(1).map(|event| event.id),
        })
    }
}

impl HoursSource {
    fn validate(&self, saved: &Saved) -> Result<LiveCheckpoint, FailoverError> {
        LiveCheckpoint::resume(
            saved.checkpoint.as_bytes(),
            saved.pin,
            &self.operation,
            self.exposure,
            self.status,
            self.scope,
        )
        .map_err(|_| REFUSED)
    }
}

impl Failover {
    /// Only the registered actor may answer. A repeated request uses
    /// the CP record and rechecks the current sampler plus the held files.
    /// This is not a successful archive or ClickHouse comparison.
    pub async fn check_live_hours_on(
        &self,
        id: Uuid,
        plan: Option<&ArchivePlan>,
        input: &Inventory,
        endpoint: Endpoint<'_>,
    ) -> Result<LiveCheckpoint, FailoverError> {
        Box::pin(self.hours_exchange(id, plan, Some(input), None, endpoint, None)).await
    }

    /// Cold diagnostic only. Both checkpoint records and the pre-existing
    /// archive selection are mandatory. No service is allowed to recapture.
    pub async fn compare_live_hours_on(
        &self,
        id: Uuid,
        plan: Option<&ArchivePlan>,
        endpoint: Endpoint<'_>,
    ) -> Result<serde_json::Value, FailoverError> {
        Box::pin(self.compare_hours(id, plan, endpoint, None)).await
    }

    async fn compare_hours(
        &self,
        id: Uuid,
        plan: Option<&ArchivePlan>,
        endpoint: Endpoint<'_>,
        pair: Option<registered::Pair<'_>>,
    ) -> Result<serde_json::Value, FailoverError> {
        let expected = pair.map(|p| p.copy().pin());
        let before = Box::pin(Review::inspect(self, id, plan, None, expected, None, pair)).await?;
        let copy = before.copy.ok_or(CLOSED)?;
        let prior = before.completed.ok_or(CLOSED)?;
        let job = HoursJob::reopen(&before.source, before.manifest.ok_or(REFUSED)?, &prior)
            .map_err(|_| REFUSED)?;
        Box::pin(registered::commit(before.locked, pair)).await?;
        let result = Box::pin(job.compare(endpoint, &before.source, copy.clone(), None))
            .await
            .map_err(|_| CLOSED)?;
        // A fresh actor and sampler re-open the original pair after the
        // independent object and analytics reads, including failed comparisons.
        let after =
            Box::pin(self.hours_exchange(id, plan, None, Some(&copy), endpoint, pair)).await?;
        let audit = Box::pin(Review::inspect(
            self,
            id,
            plan,
            None,
            Some(&copy),
            None,
            pair,
        ))
        .await?;
        if audit.context != before.context
            || audit.manifest != before.manifest
            || audit.reserved != before.reserved
            || audit.completion_id != before.completion_id
            || prior != after
            || audit.completed.as_ref() != Some(&after)
        {
            return Err(REFUSED);
        }
        Box::pin(registered::commit(audit.locked, pair)).await?;
        comparison_summary(result)
    }

    /// Resume a completed pair after losing all process memory. The original
    /// step 9 archive plan is still checked. This grants no authority to create
    /// a reservation or issue a second request to the billing producer.
    pub async fn resume_live_hours_on(
        &self,
        id: Uuid,
        plan: Option<&ArchivePlan>,
        endpoint: Endpoint<'_>,
    ) -> Result<LiveCheckpoint, FailoverError> {
        Box::pin(self.hours_exchange(id, plan, None, None, endpoint, None)).await
    }

    pub(crate) async fn check_planned_hours_on(
        &self,
        id: Uuid,
        plan: Option<&ArchivePlan>,
        input: &Inventory,
        expected: &LedgerPin,
        endpoint: Endpoint<'_>,
    ) -> Result<LiveCheckpoint, FailoverError> {
        Box::pin(self.hours_exchange(id, plan, Some(input), Some(expected), endpoint, None)).await
    }

    async fn hours_exchange(
        &self,
        id: Uuid,
        plan: Option<&ArchivePlan>,
        input: Option<&Inventory>,
        expected: Option<&LedgerPin>,
        endpoint: Endpoint<'_>,
        pair: Option<registered::Pair<'_>>,
    ) -> Result<LiveCheckpoint, FailoverError> {
        let mut first =
            Box::pin(Review::inspect(self, id, plan, input, expected, None, pair)).await?;
        if let Some(completed) = first.completed {
            let job = HoursJob::reopen(&first.source, first.manifest.ok_or(REFUSED)?, &completed)
                .map_err(|_| REFUSED)?;
            Box::pin(registered::commit(first.locked, pair)).await?;
            let reply = Box::pin(job.run(endpoint, &first.source))
                .await
                .map_err(|_| CLOSED)?;
            let after =
                Box::pin(Review::inspect(self, id, plan, input, expected, None, pair)).await?;
            if after.context != first.context
                || after.manifest != first.manifest
                || after.reserved != first.reserved
                || after.completion_id != first.completion_id
                || after.completed.as_ref() != Some(&completed)
                || reply != completed
            {
                return Err(REFUSED);
            }
            Box::pin(registered::commit(after.locked, pair)).await?;
            return Ok(completed);
        }
        let input = input.ok_or(CLOSED)?;
        if first.reserved.is_some() {
            return Err(CLOSED);
        }
        audit::step_event(
            &mut first.locked.tx,
            Run::Restore,
            "9.hours",
            serde_json::json!(first.context),
        )
        .await?;
        first.locked.tx.commit().await?;
        // Never hold database locks while waiting for the two producers.
        let prior = Box::pin(Review::read(self, id, plan, Some(input), expected)).await?;
        let reservation = prior.reserved.ok_or(REFUSED)?;
        if prior.context != first.context || prior.completed.is_some() {
            return Err(REFUSED);
        }
        prior.locked.tx.commit().await?;
        let job = HoursJob::new(&prior.source, input, None).map_err(|_| REFUSED)?;
        let checkpoint = Box::pin(job.run(endpoint, &prior.source))
            .await
            .map_err(|_| CLOSED)?;
        let (bytes, pin) = checkpoint.encode().map_err(|_| REFUSED)?;
        let saved = Saved {
            operation_id: id,
            reservation,
            reservation_digest: first.context.digest(None)?,
            observed: None,
            pin,
            checkpoint: String::from_utf8(bytes).map_err(|_| REFUSED)?,
        };
        let mut after = Box::pin(Review::read(self, id, plan, Some(input), expected)).await?;
        if after.context != first.context
            || after.reserved != Some(reservation)
            || after.completed.is_some()
        {
            return Err(REFUSED);
        }
        let exact = after.source.validate(&saved)?;
        audit::step_event(
            &mut after.locked.tx,
            Run::Restore,
            "9.hours",
            serde_json::json!(saved),
        )
        .await?;
        after.locked.tx.commit().await?;
        Ok(exact)
    }
}

pub(super) fn comparison_summary(
    result: crate::host::recovery::Summary,
) -> Result<serde_json::Value, FailoverError> {
    use crate::host::recovery::Summary;
    match result {
        Summary::Passed {
            archive_days,
            sealed_rows,
            analytics_checked,
        } => Ok(
            serde_json::json!({"archive_days":archive_days,"sealed_rows":sealed_rows,"analytics_checked":analytics_checked}),
        ),
        Summary::AnalyticsMismatch => Err(FailoverError("ledger_clickhouse_mismatch")),
        Summary::AnalyticsUnavailable => Err(FailoverError("ledger_clickhouse_read")),
        Summary::NoComparableHours => Err(FailoverError("ledger_no_comparable_hours")),
        Summary::ArchiveUnavailable => Err(FailoverError("ledger_archive_incomplete")),
        Summary::Rejected => Err(REFUSED),
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct RegisteredHours {
    pub prior: LiveCheckpoint,
    pub status: Uuid,
    pub exposure: ReceiptRef,
    pub scope: [u8; 32],
    pub manifest: [u8; 32],
}

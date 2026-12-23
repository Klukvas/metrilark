//! Diagnostic for ordinary replay without a gap. A matching worker cut
//! cannot establish the billable hours or authorize release.
use super::super::{transition, verify::Attempt};
use super::Operation;
use super::{Entry, Failover, FailoverError, Locked, Stage, Uuid, archive, origin::Ready};
use crate::host::recovery::{Endpoint, retained_source};
use crate::restore::journal::{live, rollback::CursorLead};
use crate::restore::services;
use chrono::{DateTime, Duration, Timelike, Utc};
use metrilark_ingestion::budget_sampler::seed::{OrganizationScope, Scope, SourceContext};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;

// The receipt writers for the live drills: no environment gate of their
// own, so they are absent from a build without `test-hooks`.
#[cfg(feature = "test-hooks")]
#[path = "ledger_gap_retained_pin.rs"]
mod pin;

const CLOSED: FailoverError = FailoverError("ledger_replay_unconfirmed");

#[derive(Debug, PartialEq, Eq)]
pub(in crate::restore::cp_failover) struct Retained {
    event: Uuid,
    entry: Entry,
    marker: Option<(Uuid, Receipt)>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    pause: Uuid,
    operation_id: Uuid,
    opening: Uuid,
    origin: [u8; 32],
    sha256: [u8; 32],
    // Older receipts can still be inspected but cannot drive a node read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<SourceBounds>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceBounds {
    certificate: Uuid,
    from_hour: DateTime<Utc>,
}

impl Retained {
    pub(in crate::restore::cp_failover) fn parse(
        pause: Uuid,
        (event, details): (Uuid, &Value),
        marker: Option<(Uuid, &Value)>,
    ) -> Option<Box<Self>> {
        let entry: Entry = serde_json::from_value(details.get("result")?.clone()).ok()?;
        if entry.pause != pause
            || entry.operation_id.is_nil()
            || !matches!(entry.stage, Stage::ReplayPending { .. })
            || *details != json!({"step":"9","result":entry})
        {
            return None;
        }
        let mut range = Self {
            event,
            entry,
            marker: None,
        };
        if let Some((id, row)) = marker {
            let receipt: Receipt = serde_json::from_value(row.get("result")?.clone()).ok()?;
            if *row != json!({"step":"9.retained","result":receipt})
                || receipt != range.receipt(receipt.sha256, receipt.source).ok()?
            {
                return None;
            }
            range.marker = Some((id, receipt));
        }
        Some(Box::new(range))
    }

    fn receipt(
        &self,
        sha256: [u8; 32],
        source: Option<SourceBounds>,
    ) -> Result<Receipt, FailoverError> {
        let Stage::ReplayPending { origin, .. } = self.entry.stage else {
            return Err(CLOSED);
        };
        if sha256 == [0; 32]
            || source.is_some_and(|s| {
                s.certificate.is_nil()
                    || s.from_hour.minute() != 0
                    || s.from_hour.second() != 0
                    || s.from_hour.nanosecond() != 0
            })
        {
            return Err(CLOSED);
        }
        Ok(Receipt {
            pause: self.entry.pause,
            operation_id: self.entry.operation_id,
            opening: self.event,
            origin,
            sha256,
            source,
        })
    }

    fn operation(
        &self,
        snapshot: &crate::restore::journal::exposure::ExposureSnapshot,
    ) -> Result<Operation, FailoverError> {
        let Stage::ReplayPending { from, through, .. } = self.entry.stage else {
            return Err(CLOSED);
        };
        let bounds = self
            .marker
            .as_ref()
            .and_then(|(_, r)| r.source)
            .ok_or(CLOSED)?;
        let to_hour = snapshot
            .h0_hour
            .and_then(|h| h.checked_add_signed(Duration::hours(1)))
            .ok_or(CLOSED)?;
        let op = Operation {
            operation_id: self.entry.operation_id,
            target: from.origin,
            scope: Scope {
                organization: OrganizationScope::All,
                from_hour: bounds.from_hour,
                to_hour,
            },
            source: SourceContext {
                cp_cursor: from,
                frozen_cut: through,
                ordinary_certificate_id: bounds.certificate,
                hourly_body: None,
                prior_input_body: None,
            },
        };
        services::retained::status_pin(&op, snapshot).map_err(|_| CLOSED)?;
        Ok(op)
    }

    fn pin(&self) -> Option<[u8; 32]> {
        self.marker.as_ref().map(|(_, r)| r.sha256)
    }

    async fn recheck(&self, cp: &Failover, attempt: &Attempt) -> Result<Ready, FailoverError> {
        let Stage::ReplayPending { through, .. } = self.entry.stage else {
            return Err(CLOSED);
        };
        let mut tx = cp.pool.begin().await?;
        Box::pin(attempt.recheck(&mut tx, cp.run)).await?;
        let ready = Box::pin(Locked::audit_origin(
            &mut tx,
            self.entry.pause,
            self.entry.operation_id,
            self.event,
            through,
        ))
        .await?;
        if ready.replay()? != self.entry.stage {
            return Err(CLOSED);
        }
        archive::history(&mut tx, self.entry.pause, None).await?;
        tx.rollback().await?;
        Ok(ready)
    }

    async fn inspect(
        &self,
        cp: &Failover,
        attempt: &Attempt,
        journal: &PgPool,
        lead: &mut CursorLead,
        endpoint: Option<Endpoint<'_>>,
    ) -> Result<Option<[u8; 32]>, FailoverError> {
        let original = Box::pin(self.recheck(cp, attempt)).await?;
        let at = original.observed.mirror_at.ok_or(CLOSED)?;
        let Stage::ReplayPending { from, through, .. } = self.entry.stage else {
            return Err(CLOSED);
        };
        let mut held = live::after_worker(journal, through, at)
            .await
            .map_err(|_| CLOSED)?;
        held.require_worker_cut().await.map_err(|_| CLOSED)?;
        let digest = Box::pin(held.monitor(lead, async |witness, snapshot, check| {
            let source = witness.original(from, at).map_err(|_| CLOSED)?;
            original.observed.check_journal(&source, snapshot)?;
            live::compare_worker(journal, at, witness, snapshot)
                .await
                .map_err(|_| CLOSED)?;
            let digest = if let Some(endpoint) = endpoint {
                let op = self.operation(snapshot)?;
                let expected = self.pin().ok_or(CLOSED)?;
                let digest = Box::pin(retained_source(
                    endpoint,
                    &op,
                    original.observed.volume,
                    snapshot.clone(),
                    self.entry.pause,
                    Some(expected),
                ))
                .await
                .map_err(|_| CLOSED)?
                .ok_or(CLOSED)?;
                live::compare_worker(journal, at, witness, snapshot)
                    .await
                    .map_err(|_| CLOSED)?;
                Some(digest)
            } else {
                None
            };
            if Box::pin(self.recheck(cp, attempt)).await? != original {
                return Err(CLOSED);
            }
            check.confirm().await.map_err(|_| CLOSED)?;
            Ok(digest)
        }))
        .await
        .map_err(|_| CLOSED)??;
        held.release().await.map_err(|_| CLOSED)?;
        Ok(digest)
    }
}

impl Failover {
    /// Check only the positions for the current step 15 reservation.
    /// Always require independent hourly evidence after this read.
    pub async fn check_retained_replay(
        &self,
        attempt: &Attempt,
        journal: &PgPool,
    ) -> Result<(), FailoverError> {
        Box::pin(self.inspect_retained(attempt, journal, None))
            .await
            .map(drop)
    }

    /// Reopen the certified hours under the current step 15 reservation.
    /// The digest still needs an independent comparison before release.
    pub async fn check_retained_hours(
        &self,
        attempt: &Attempt,
        journal: &PgPool,
        endpoint: Endpoint<'_>,
    ) -> Result<[u8; 32], FailoverError> {
        Box::pin(self.inspect_retained(attempt, journal, Some(endpoint)))
            .await?
            .ok_or(CLOSED)
    }

    async fn inspect_retained(
        &self,
        attempt: &Attempt,
        journal: &PgPool,
        endpoint: Option<Endpoint<'_>>,
    ) -> Result<Option<[u8; 32]>, FailoverError> {
        let range = attempt.retained().ok_or(CLOSED)?;
        if journal.options().get_max_connections() < 2 {
            return Err(CLOSED);
        }
        let mut lead = CursorLead::take(journal).await.map_err(|_| CLOSED)?;
        let result = Box::pin(range.inspect(self, attempt, journal, &mut lead, endpoint)).await;
        lead.release().await;
        result
    }
}

impl Locked {
    pub(super) async fn retained_record(&mut self) -> Result<Box<Retained>, FailoverError> {
        let current = Box::pin(transition::retained_tail(&mut self.tx)).await?;
        if self.opened != Some(current.event)
            || current.entry.pause != self.pause
            || current.entry.operation_id != self.operation_id
            || self.stages.as_slice() != std::slice::from_ref(&current.entry.stage)
        {
            return Err(CLOSED);
        }
        Ok(current)
    }
}

impl Failover {
    /// The caller must still check the actor's files and the independent
    /// hourly totals. This never marks a verification as successful.
    pub async fn retained_source_pin(
        &self,
        attempt: &Attempt,
        journal: &PgPool,
    ) -> Result<[u8; 32], FailoverError> {
        let original = attempt.retained().and_then(Retained::pin).ok_or(CLOSED)?;
        Box::pin(self.check_retained_replay(attempt, journal)).await?;
        Ok(original)
    }
}

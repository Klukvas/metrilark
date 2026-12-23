//! Signed quota cells plus the writer's uncounted committed rows.
use crate::http::{EntitlementState, Resolved};
use crate::journal::{EnvKind, UnavailableReason};
use crate::journal_pg::{BudgetSnapshot, LocalDelta, QuotaCell};
use metrilark_metering::{horizon_quota_stalled, quota_stopped};

/// A request-local sampler cut with a live process delta. No quota is reserved.
#[derive(Clone, Debug)]
pub struct QuotaCheck {
    tenant: crate::journal::AuthorizedTenant,
    quota: Option<std::sync::Arc<crate::http::control::WindowQuota>>,
    internal: bool,
    snapshot: std::sync::Arc<BudgetSnapshot>,
    delta: LocalDelta,
    reader: Option<super::budget::BudgetReader>,
}

impl QuotaCheck {
    pub(super) fn new(
        record: &Resolved,
        snapshot: std::sync::Arc<BudgetSnapshot>,
        delta: &LocalDelta,
        reader: Option<super::budget::BudgetReader>,
    ) -> Self {
        Self {
            tenant: record.tenant.clone(),
            quota: record.plan.quota.clone(),
            internal: matches!(record.plan.state, EntitlementState::Internal),
            snapshot,
            delta: delta.clone(),
            reader,
        }
    }
    pub(crate) fn stopped_at(
        &self,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<bool, UnavailableReason> {
        if !self.internal
            && self
                .quota
                .as_ref()
                .is_some_and(|quota| now < quota.start || now >= quota.end)
        {
            return Err(UnavailableReason::BudgetSnapshotMissing);
        }
        self.stopped()
    }
    /// Re-read local commits at the class's actual admission step.
    pub(crate) fn stopped(&self) -> Result<bool, UnavailableReason> {
        self.stopped_with(&self.snapshot, true)
    }

    fn stopped_with(
        &self,
        snapshot: &BudgetSnapshot,
        retry: bool,
    ) -> Result<bool, UnavailableReason> {
        let delta = &self.delta;
        if !snapshot.quota_epoch_ready {
            return Err(UnavailableReason::SeedPending);
        }
        if self.internal {
            return Ok(false);
        }
        let quota = self
            .quota
            .as_ref()
            .ok_or(UnavailableReason::CpSnapshotInconsistent)?;
        let (start, end) = (quota.start, quota.end);
        if start >= end || snapshot.written_at < start || snapshot.written_at >= end {
            return Err(UnavailableReason::BudgetSnapshotMissing);
        }
        let boundary = snapshot
            .counted
            .ok_or(UnavailableReason::BudgetSnapshotMissing)?;
        let Some(delta) = delta.uncounted_for(boundary, self.tenant.organization_id, start, end)
        else {
            // Another request may have pruned this cut while the body was read.
            // Retry with the reader's fresh cut and its matching local overlay.
            if retry
                && let Some(result) = self.reader.as_ref().and_then(|reader| {
                    reader.with_snapshot(|snapshot| self.stopped_with(snapshot, false))
                })
            {
                return result;
            }
            return Err(UnavailableReason::BudgetSnapshotMissing);
        };
        let limits = quota.limits;
        if !limits.valid() {
            return Err(UnavailableReason::CpSnapshotInconsistent);
        }
        let staging = self.tenant.env_kind == EnvKind::Staging;
        let mut count = 0_i128;
        for source_class in [1, 2] {
            // Both ordinary billable and bot staging rows consume staging volume.
            // Diagnostic rows never consume a window quota.
            for bill_class in 1..=if staging { 2 } else { 1 } {
                let cell = QuotaCell {
                    organization_id: self.tenant.organization_id,
                    env_kind: if staging { 2 } else { 1 },
                    source_class,
                    bill_class,
                };
                let value = snapshot
                    .quota
                    .get(&cell)
                    .ok_or(UnavailableReason::BudgetSnapshotMissing)?;
                // 2-38: only a row of this window may meet this window's
                // limits. A row of the window before the change (the sampler
                // refreshes its CP windows on its own period) counts as the
                // zero the new window still holds; the own delta below is
                // already cut to `start..end`, so nothing of it is lost.
                let counted = if value.window_start == start {
                    i128::from(value.count)
                } else {
                    0
                };
                count += counted + i128::from(delta.get(&cell).copied().unwrap_or(0));
            }
        }
        let trusted = self.tenant.source_class == crate::SourceClass::TrustedServer;
        let stop = limits.stop_point(trusted, staging);
        if horizon_quota_stalled(snapshot.global.horizon_lag_ms, count, stop) {
            return Err(UnavailableReason::HorizonStalledQuotaStop);
        }
        Ok(quota_stopped(count, stop))
    }
}

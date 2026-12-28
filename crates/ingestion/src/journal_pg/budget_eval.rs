//! Admission verdict of the budget snapshot (2-01 S6, D6; ADR-0001 §9,
//! ADR-0004 п. 6, К-9). Pure: no clock, no I/O.
//!
//! Closed order of checks: Missing/Stale → VolumeLow → JournalFull →
//! KeyBudget → HorizonStalledAll → OrganizationJournalShare → for lane 2:
//! SideStagingPool, then OrganizationSideShare. Budgets refuse at
//! `used >= limit`, free space below 2 GiB, horizon lag above 180 s.
//! Outside S6: seed pending, horizon stop per quota point, 15 EPS and the
//! 429 of the organization key share (2-02/2-03 use [`signals`]).
use super::budget::{BudgetSnapshot, Observation};
use crate::budget_sampler::{
    HORIZON_ALERT, HORIZON_STALLED_ALL, Lane, exhausted, limits, volume_low,
};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BudgetRefusal {
    #[error("budget_snapshot_missing")]
    Missing,
    #[error("budget_snapshot_stale")]
    Stale,
    #[error("budget_volume_low")]
    VolumeLow,
    #[error("budget_journal_full")]
    JournalFull,
    #[error("budget_key_budget")]
    KeyBudget,
    #[error("budget_horizon_stalled_all")]
    HorizonStalledAll,
    #[error("budget_organization_journal_share")]
    OrganizationJournalShare,
    #[error("budget_side_staging_pool")]
    SideStagingPool,
    #[error("budget_organization_side_share")]
    OrganizationSideShare,
}

impl BudgetRefusal {
    /// The closed list in check order.
    pub const ALL: [Self; 9] = [
        Self::Missing,
        Self::Stale,
        Self::VolumeLow,
        Self::JournalFull,
        Self::KeyBudget,
        Self::HorizonStalledAll,
        Self::OrganizationJournalShare,
        Self::SideStagingPool,
        Self::OrganizationSideShare,
    ];

    pub const fn code(self) -> &'static str {
        match self {
            Self::Missing => "budget_snapshot_missing",
            Self::Stale => "budget_snapshot_stale",
            Self::VolumeLow => "budget_volume_low",
            Self::JournalFull => "budget_journal_full",
            Self::KeyBudget => "budget_key_budget",
            Self::HorizonStalledAll => "budget_horizon_stalled_all",
            Self::OrganizationJournalShare => "budget_organization_journal_share",
            Self::SideStagingPool => "budget_side_staging_pool",
            Self::OrganizationSideShare => "budget_organization_side_share",
        }
    }
}

/// The verdict for one organization and lane at one observation.
pub fn evaluate(
    observation: Observation<'_>,
    organization: Uuid,
    lane: Lane,
) -> Result<(), BudgetRefusal> {
    let snapshot = match observation {
        Observation::Missing => return Err(BudgetRefusal::Missing),
        Observation::Stale => return Err(BudgetRefusal::Stale),
        Observation::Fresh { snapshot, .. } => snapshot,
    };
    let l = limits();
    let global = snapshot.global;
    let own = snapshot.organization(organization);
    let checks = [
        (
            volume_low(global.free_bytes, l.free_min_bytes),
            BudgetRefusal::VolumeLow,
        ),
        (
            exhausted(global.unprocessed_bytes, l.journal_bytes),
            BudgetRefusal::JournalFull,
        ),
        (
            exhausted(global.key_bytes, l.key_bytes),
            BudgetRefusal::KeyBudget,
        ),
        (
            lag_above(global.horizon_lag_ms, HORIZON_STALLED_ALL.as_millis()),
            BudgetRefusal::HorizonStalledAll,
        ),
        (
            exhausted(own.unprocessed_bytes, l.organization_journal_bytes),
            BudgetRefusal::OrganizationJournalShare,
        ),
        (
            lane == Lane::Side && exhausted(global.side_pool_bytes, l.side_pool_bytes),
            BudgetRefusal::SideStagingPool,
        ),
        (
            lane == Lane::Side && exhausted(own.side_bytes, l.organization_side_bytes),
            BudgetRefusal::OrganizationSideShare,
        ),
    ];
    checks
        .into_iter()
        .find(|(refused, _)| *refused)
        .map_or(Ok(()), |(_, refusal)| Err(refusal))
}

impl BudgetSnapshot {
    /// The side pool, or the share of `organization` in it, is filled so far
    /// that engagement signals are no longer written (ADR-0011). No refusal:
    /// events of any class go on until [`evaluate`] stops them.
    pub fn side_pool_pressed(&self, organization: Uuid) -> bool {
        let l = limits();
        exhausted(self.global.side_pool_bytes, l.side_pool_shed_bytes)
            || exhausted(
                self.organization(organization).side_bytes,
                l.organization_side_shed_bytes,
            )
    }
}

/// Numbers and flags for 2-02/2-03 (no refusal by themselves).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BudgetSignals {
    pub horizon_lag_ms: u64,
    /// Lag above 60 s: alert, 503 near a quota stop point (2-03).
    pub horizon_alert: bool,
    pub organization_key_bytes: u64,
    /// Organization key bytes in ‰ of its 20 % share (floor).
    pub organization_key_permille: u64,
    /// ≥ 80 % of the share: the 15 EPS limit of 2-03.
    pub organization_key_flag: bool,
    /// ≥ 100 % of the share: 429 `rate_limited` (2-02/2-03).
    pub organization_key_full: bool,
}

pub fn signals(snapshot: &BudgetSnapshot, organization: Uuid) -> BudgetSignals {
    let l = limits();
    let key_bytes = snapshot.organization(organization).key_bytes;
    let lag = snapshot.global.horizon_lag_ms;
    let permille = u128::from(key_bytes) * 1_000 / u128::from(l.organization_key_bytes.max(1));
    BudgetSignals {
        horizon_lag_ms: lag,
        horizon_alert: lag_above(lag, HORIZON_ALERT.as_millis()),
        organization_key_bytes: key_bytes,
        organization_key_permille: u64::try_from(permille).unwrap_or(u64::MAX),
        organization_key_flag: exhausted(key_bytes, l.organization_key_flag_bytes),
        organization_key_full: exhausted(key_bytes, l.organization_key_bytes),
    }
}

fn lag_above(lag_ms: u64, bound_ms: u128) -> bool {
    u128::from(lag_ms) > bound_ms
}

#[cfg(test)]
mod tests;

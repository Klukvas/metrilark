//! What a `changePlan` / `previewPlanChange` request is (OpenAPI 4-04,
//! ADR-0004 п. 2, ADR-0003 п. 11). Classification only: the operations add
//! the read-only mode, rate limits and step-up freshness around it.

use crate::adapter::ChangeTiming;
use crate::catalog::{CatalogPlan, NotPurchasable, purchasable};
use crate::dates::next_window_start;
use crate::state::StoredState;
use chrono::{DateTime, Utc};
use thiserror::Error;

/// `PlanChangeRequest.plan_id`: a catalog plan, `cancel` or `resume`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangeTarget {
    Plan(String),
    Cancel,
    Resume,
}

impl ChangeTarget {
    pub fn parse(raw: &str) -> Self {
        match raw {
            "cancel" => Self::Cancel,
            "resume" => Self::Resume,
            plan_id => Self::Plan(plan_id.to_owned()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    /// Higher Q: applies now and charges at once.
    Upgrade,
    /// Lower Q: from the next quota window.
    Downgrade,
    /// `cancel_at_period_end`.
    Cancel,
    /// Drops `cancel_at_period_end` before the period ends.
    Resume,
    /// The current plan while a downgrade is scheduled: drops the schedule,
    /// no money moves (находка 4-12 A2-13).
    CancelScheduledDowngrade,
}

impl ChangeKind {
    /// `PlanChangePreview.kind`.
    pub const fn preview_kind(self) -> &'static str {
        match self {
            Self::Upgrade => "upgrade",
            Self::Downgrade => "downgrade",
            Self::Cancel => "cancel",
            Self::Resume | Self::CancelScheduledDowngrade => "resume",
        }
    }

    /// `x-step-up-condition: plan-upgrade-or-cancel`.
    pub const fn needs_step_up(self) -> bool {
        match self {
            Self::Upgrade | Self::Cancel => true,
            Self::Downgrade | Self::Resume | Self::CancelScheduledDowngrade => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlanChange {
    pub kind: ChangeKind,
    /// `false` for a repeat (the same scheduled downgrade, a second
    /// `cancel`): 202 with the current subscription, no provider call.
    pub calls_provider: bool,
}

#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum ChangeRefused {
    /// 409 `invalid_state`.
    #[error("subscription state does not allow this change")]
    InvalidState,
    /// 422 `validation_failed`, `/plan_id` `not_allowed`.
    #[error("plan cannot be bought: {0}")]
    NotAllowed(NotPurchasable),
}

/// The stored subscription as `changePlan` sees it.
#[derive(Debug, Clone, Copy)]
pub struct CurrentSubscription<'a> {
    pub state: StoredState,
    pub plan: &'a CatalogPlan,
    pub cancel_at_period_end: bool,
    pub current_period_end: Option<DateTime<Utc>>,
    pub scheduled_plan_id: Option<&'a str>,
}

/// Classifies a request. `target_plan` is the catalog row of a
/// [`ChangeTarget::Plan`] (`None` if absent from the catalog). As in
/// `createCheckout`, a plan that cannot be bought is refused (422) before
/// the state is looked at (409).
pub fn classify(
    current: Option<&CurrentSubscription<'_>>,
    target: &ChangeTarget,
    target_plan: Option<&CatalogPlan>,
    now: DateTime<Utc>,
) -> Result<PlanChange, ChangeRefused> {
    if let ChangeTarget::Plan(plan_id) = target {
        let is_current = current.is_some_and(|current| current.plan.id == *plan_id);
        if !is_current {
            purchasable(target_plan).map_err(ChangeRefused::NotAllowed)?;
        }
    }
    let current = current.ok_or(ChangeRefused::InvalidState)?;
    if matches!(current.state, StoredState::Pending | StoredState::Canceled) {
        return Err(ChangeRefused::InvalidState);
    }
    match target {
        ChangeTarget::Cancel => Ok(PlanChange {
            kind: ChangeKind::Cancel,
            calls_provider: !current.cancel_at_period_end,
        }),
        ChangeTarget::Resume => {
            let before_end = current.current_period_end.is_some_and(|end| now < end);
            if current.cancel_at_period_end && before_end {
                Ok(change(ChangeKind::Resume))
            } else {
                Err(ChangeRefused::InvalidState)
            }
        }
        ChangeTarget::Plan(plan_id) => plan_switch(current, plan_id, target_plan),
    }
}

fn plan_switch(
    current: &CurrentSubscription<'_>,
    plan_id: &str,
    target_plan: Option<&CatalogPlan>,
) -> Result<PlanChange, ChangeRefused> {
    if current.state == StoredState::PastDue || current.cancel_at_period_end {
        return Err(ChangeRefused::InvalidState);
    }
    if plan_id == current.plan.id {
        return match current.scheduled_plan_id {
            Some(_) => Ok(change(ChangeKind::CancelScheduledDowngrade)),
            None => Err(ChangeRefused::InvalidState),
        };
    }
    if current.scheduled_plan_id == Some(plan_id) {
        return Ok(PlanChange {
            kind: ChangeKind::Downgrade,
            calls_provider: false,
        });
    }
    let target_q = target_plan.and_then(|plan| plan.included_events);
    let higher = match (target_q, current.plan.included_events) {
        (Some(target), Some(now)) => target > now,
        _ => return Err(ChangeRefused::InvalidState),
    };
    Ok(change(if higher {
        ChangeKind::Upgrade
    } else {
        ChangeKind::Downgrade
    }))
}

const fn change(kind: ChangeKind) -> PlanChange {
    PlanChange {
        kind,
        calls_provider: true,
    }
}

/// What the provider is asked to do for a change that calls it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderCall {
    ChangePlan {
        plan_id: String,
        timing: ChangeTiming,
    },
    CancelAtPeriodEnd,
    Resume,
}

/// The provider call of a classified change. A downgrade is scheduled for
/// the start of the next quota window, the moment its plan version starts;
/// dropping a scheduled downgrade is a change back to the current plan now.
/// `None` when a plan kind has no plan target or the next window is past the
/// last date chrono represents.
pub fn provider_call(
    kind: ChangeKind,
    target: &ChangeTarget,
    current_plan: &str,
    now: DateTime<Utc>,
) -> Option<ProviderCall> {
    let plan_call = |plan_id: &str, timing| ProviderCall::ChangePlan {
        plan_id: plan_id.to_owned(),
        timing,
    };
    match (kind, target) {
        (ChangeKind::Upgrade, ChangeTarget::Plan(plan_id)) => {
            Some(plan_call(plan_id, ChangeTiming::Now))
        }
        (ChangeKind::Downgrade, ChangeTarget::Plan(plan_id)) => Some(plan_call(
            plan_id,
            ChangeTiming::At(next_window_start(now)?),
        )),
        (ChangeKind::CancelScheduledDowngrade, _) => {
            Some(plan_call(current_plan, ChangeTiming::Now))
        }
        (ChangeKind::Cancel, _) => Some(ProviderCall::CancelAtPeriodEnd),
        (ChangeKind::Resume, _) => Some(ProviderCall::Resume),
        (ChangeKind::Upgrade | ChangeKind::Downgrade, _) => None,
    }
}

#[cfg(test)]
mod tests;

//! How a provider event or a provider snapshot changes the stored
//! `subscription` row (ADR-0004 п. 2а). `none` and `trialing` are never
//! stored: `organization_billing_state` computes them, as it computes the
//! rights; this module only keeps the row in the provider's state.

use crate::adapter::ProviderSubscription;
use crate::webhook::{EventKind, ProviderRef, ProviderState, WebhookEvent};
use chrono::{DateTime, Utc};

/// `subscription.state` (CHECK of 2-03).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoredState {
    Pending,
    Active,
    PastDue,
    Canceled,
}

impl StoredState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Active => "active",
            Self::PastDue => "past_due",
            Self::Canceled => "canceled",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "pending" => Some(Self::Pending),
            "active" => Some(Self::Active),
            "past_due" => Some(Self::PastDue),
            "canceled" => Some(Self::Canceled),
            _ => None,
        }
    }
}

/// The columns of `subscription` the rules write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubscriptionRow {
    pub plan_id: String,
    pub state: StoredState,
    pub provider_ref: Option<ProviderRef>,
    pub past_due_since: Option<DateTime<Utc>>,
    pub current_period_end: Option<DateTime<Utc>>,
    pub canceled_at: Option<DateTime<Utc>>,
    pub cancel_at_period_end: bool,
    pub scheduled_plan_id: Option<String>,
}

/// A stored row with the moment it was last written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredSubscription {
    pub row: SubscriptionRow,
    pub updated_at: DateTime<Utc>,
}

/// What applying one event means for the row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Applied {
    /// Write this row.
    Write(SubscriptionRow),
    /// The event does not touch the subscription (checkout failed or
    /// expired, unknown type).
    Unchanged,
    /// Older than the stored row: ask the provider ([`from_provider`]).
    Stale,
    /// A subscription event for a reference no stored row carries: keep the
    /// inbox row; `checkout.completed` or reconciliation brings the row.
    Unmatched,
}

/// The rule of one event against the organization's stored row.
pub fn apply(stored: Option<&StoredSubscription>, event: &WebhookEvent) -> Applied {
    let touches_subscription = !matches!(
        event.kind,
        EventKind::CheckoutFailed { .. } | EventKind::CheckoutExpired { .. } | EventKind::Unknown
    );
    if !touches_subscription {
        return Applied::Unchanged;
    }
    if stored.is_some_and(|stored| event.created < stored.updated_at) {
        return Applied::Stale;
    }
    if let EventKind::CheckoutCompleted {
        subscription_ref,
        plan_id,
        current_period_end,
        ..
    } = &event.kind
    {
        return Applied::Write(SubscriptionRow {
            plan_id: plan_id.clone(),
            state: StoredState::Active,
            provider_ref: Some(subscription_ref.clone()),
            past_due_since: None,
            current_period_end: Some(*current_period_end),
            canceled_at: None,
            cancel_at_period_end: false,
            scheduled_plan_id: None,
        });
    }
    let Some(row) = stored.map(|stored| &stored.row) else {
        return Applied::Unmatched;
    };
    match &event.kind {
        EventKind::SubscriptionUpdated {
            subscription_ref,
            state,
            plan_id,
            current_period_end,
            cancel_at_period_end,
        } if row.provider_ref.as_ref() == Some(subscription_ref) => {
            let mut next = moved_to(row, *state, event.created, None);
            // The scheduled plan took effect, or another plan replaced the
            // schedule at once; an echo naming the current plan keeps it.
            if next.scheduled_plan_id.as_ref() == Some(plan_id) || row.plan_id != *plan_id {
                next.scheduled_plan_id = None;
            }
            next.plan_id = plan_id.clone();
            next.current_period_end = Some(*current_period_end);
            next.cancel_at_period_end = *cancel_at_period_end;
            Applied::Write(next)
        }
        EventKind::SubscriptionResumed {
            subscription_ref,
            current_period_end,
        } if row.provider_ref.as_ref() == Some(subscription_ref) => {
            Applied::Write(SubscriptionRow {
                current_period_end: Some(*current_period_end),
                cancel_at_period_end: false,
                ..row.clone()
            })
        }
        EventKind::SubscriptionCancelScheduled {
            subscription_ref,
            current_period_end,
        } if row.provider_ref.as_ref() == Some(subscription_ref) => {
            Applied::Write(SubscriptionRow {
                current_period_end: Some(*current_period_end),
                cancel_at_period_end: true,
                ..row.clone()
            })
        }
        EventKind::SubscriptionCanceled {
            subscription_ref,
            canceled_at,
        } if row.provider_ref.as_ref() == Some(subscription_ref) => Applied::Write(moved_to(
            row,
            ProviderState::Canceled,
            event.created,
            Some(*canceled_at),
        )),
        _ => Applied::Unmatched,
    }
}

/// What a written row means for the organization's plan versions (D-14,
/// data-model `plan_version`: a scheduled downgrade is stored once, as a
/// future version).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VersionWrites {
    /// The row's plan is confirmed: the storage starts a version unless the
    /// latest one already carries the plan.
    pub confirm_plan: bool,
    /// A scheduled downgrade was dropped for another plan: that plan is
    /// written over the downgrade's version at the next quota window.
    pub override_schedule: bool,
}

/// A paying row confirms its plan, except when only the schedule changed:
/// `changePlan` mirrors a downgrade with its own future version, and the
/// provider's echo of it still names the current plan.
pub fn version_writes(stored: Option<&SubscriptionRow>, next: &SubscriptionRow) -> VersionWrites {
    let paying = matches!(next.state, StoredState::Active | StoredState::PastDue);
    let schedule_only = stored.is_some_and(|stored| {
        stored.plan_id == next.plan_id
            && (stored.scheduled_plan_id.is_some() || next.scheduled_plan_id.is_some())
    });
    let dropped = stored
        .and_then(|stored| stored.scheduled_plan_id.as_deref())
        .is_some_and(|scheduled| next.scheduled_plan_id.is_none() && scheduled != next.plan_id);
    VersionWrites {
        confirm_plan: paying && !schedule_only,
        override_schedule: paying && dropped,
    }
}

/// The row as the provider reports it, `observed_at` standing in for
/// moments the provider does not give.
pub fn from_provider(
    stored: Option<&SubscriptionRow>,
    snapshot: &ProviderSubscription,
    observed_at: DateTime<Utc>,
) -> SubscriptionRow {
    let base = stored.cloned().unwrap_or_else(|| SubscriptionRow {
        plan_id: snapshot.plan_id.clone(),
        state: StoredState::Active,
        provider_ref: None,
        past_due_since: None,
        current_period_end: None,
        canceled_at: None,
        cancel_at_period_end: false,
        scheduled_plan_id: None,
    });
    SubscriptionRow {
        plan_id: snapshot.plan_id.clone(),
        provider_ref: Some(snapshot.subscription_ref.clone()),
        current_period_end: snapshot.current_period_end,
        cancel_at_period_end: snapshot.cancel_at_period_end
            && snapshot.current_period_end.is_some(),
        scheduled_plan_id: snapshot.scheduled_plan_id.clone(),
        ..moved_to(&base, snapshot.state, observed_at, snapshot.canceled_at)
    }
}

/// State change with its timestamps: `active` clears `past_due_since`
/// (2-03), `past_due` keeps the first moment of the episode, `canceled`
/// keeps `past_due_since` for `unpaid_since` and needs `canceled_at`.
fn moved_to(
    row: &SubscriptionRow,
    state: ProviderState,
    at: DateTime<Utc>,
    canceled_at: Option<DateTime<Utc>>,
) -> SubscriptionRow {
    let (state, past_due_since, canceled_at) = match state {
        ProviderState::Active => (StoredState::Active, None, None),
        ProviderState::PastDue => (
            StoredState::PastDue,
            Some(match (row.state, row.past_due_since) {
                (StoredState::PastDue, Some(since)) => since,
                _ => at,
            }),
            None,
        ),
        ProviderState::Canceled => (
            StoredState::Canceled,
            row.past_due_since,
            Some(row.canceled_at.or(canceled_at).unwrap_or(at)),
        ),
    };
    SubscriptionRow {
        state,
        past_due_since,
        canceled_at,
        ..row.clone()
    }
}

#[cfg(test)]
mod tests;

//! `createCheckout`: which of the seven situations of the OpenAPI
//! description a request is in (4-12 Q-9, A2-5, A2-6). The caller reads the
//! facts under `FOR UPDATE` of the organization row, after it has expired the
//! organization's own `pending` past `expires_at`; the order here is the
//! contract's order.

use crate::catalog::NotPurchasable;
use crate::state::StoredState;
use std::time::Duration;

/// What the organization looks like to one `createCheckout` request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckoutFacts<'a> {
    /// A `maintenance_pause` row with `job = billing_write` exists.
    pub billing_write_paused: bool,
    pub requested_plan: &'a str,
    /// [`crate::catalog::purchasable`] of the requested plan.
    pub purchasable: Result<(), NotPurchasable>,
    /// Plan of the organization's live `pending` checkout, if it has one.
    pub live_pending_plan: Option<&'a str>,
    /// `subscription.state`; none without a stored row.
    pub stored: Option<StoredState>,
    /// [`crate::limits::rate_exceeded`] of the payment mutations.
    pub rate_limited: Option<Duration>,
}

/// The answer, in the order the situations are checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckoutStep {
    /// 1: 503 `billing_restoring`.
    BillingRestoring,
    /// 2: 422 `validation_failed`, `/plan_id` `not_allowed`.
    NotAllowed,
    /// 3: 201 with the live `pending`; no provider call, no budget spent.
    ReturnLivePending,
    /// 4: 409 `invalid_state` — the plan is changed with `changePlan`.
    InvalidState,
    /// 5: 429 `rate_limited`, `scope: organization`, this `Retry-After`.
    RateLimited(Duration),
    /// 6: the live `pending` of another plan expires (its session revoked),
    /// a new checkout is created — 201.
    ReplacePending,
    /// 7: a new checkout — 201.
    Create,
}

/// A stored row in these states means the provider took or is taking a
/// payment: a second subscription is never sold over it.
fn holds_subscription(state: StoredState) -> bool {
    match state {
        StoredState::Active | StoredState::PastDue | StoredState::Pending => true,
        StoredState::Canceled => false,
    }
}

pub fn decide(facts: &CheckoutFacts<'_>) -> CheckoutStep {
    if facts.billing_write_paused {
        return CheckoutStep::BillingRestoring;
    }
    if facts.purchasable.is_err() {
        return CheckoutStep::NotAllowed;
    }
    if facts.live_pending_plan == Some(facts.requested_plan) {
        return CheckoutStep::ReturnLivePending;
    }
    if facts.stored.is_some_and(holds_subscription) {
        return CheckoutStep::InvalidState;
    }
    if let Some(retry_after) = facts.rate_limited {
        return CheckoutStep::RateLimited(retry_after);
    }
    if facts.live_pending_plan.is_some() {
        return CheckoutStep::ReplacePending;
    }
    CheckoutStep::Create
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: Duration = Duration::from_secs(3_600);

    fn fresh() -> CheckoutFacts<'static> {
        CheckoutFacts {
            billing_write_paused: false,
            requested_plan: "paid_1m",
            purchasable: Ok(()),
            live_pending_plan: None,
            stored: None,
            rate_limited: None,
        }
    }

    #[test]
    fn situations_follow_the_contract_order() {
        let base = fresh();
        let rows = [
            (fresh(), CheckoutStep::Create),
            (
                CheckoutFacts {
                    billing_write_paused: true,
                    purchasable: Err(NotPurchasable::Internal),
                    stored: Some(StoredState::Active),
                    rate_limited: Some(HOUR),
                    ..base
                },
                CheckoutStep::BillingRestoring,
            ),
            (
                CheckoutFacts {
                    purchasable: Err(NotPurchasable::Trial),
                    live_pending_plan: Some("paid_1m"),
                    stored: Some(StoredState::Active),
                    ..base
                },
                CheckoutStep::NotAllowed,
            ),
            // The same plan answers before the stored state and the budget.
            (
                CheckoutFacts {
                    live_pending_plan: Some("paid_1m"),
                    stored: Some(StoredState::Pending),
                    rate_limited: Some(HOUR),
                    ..base
                },
                CheckoutStep::ReturnLivePending,
            ),
            (
                CheckoutFacts {
                    stored: Some(StoredState::PastDue),
                    rate_limited: Some(HOUR),
                    ..base
                },
                CheckoutStep::InvalidState,
            ),
            (
                CheckoutFacts {
                    live_pending_plan: Some("paid_100k"),
                    rate_limited: Some(HOUR),
                    ..base
                },
                CheckoutStep::RateLimited(HOUR),
            ),
            (
                CheckoutFacts {
                    live_pending_plan: Some("paid_100k"),
                    stored: Some(StoredState::Canceled),
                    ..base
                },
                CheckoutStep::ReplacePending,
            ),
            (
                CheckoutFacts {
                    stored: Some(StoredState::Canceled),
                    ..base
                },
                CheckoutStep::Create,
            ),
        ];
        for (facts, expected) in rows {
            assert_eq!(decide(&facts), expected, "{facts:?}");
        }
    }

    #[test]
    fn every_paying_state_refuses_a_second_checkout() {
        for state in [
            StoredState::Active,
            StoredState::PastDue,
            StoredState::Pending,
        ] {
            let facts = CheckoutFacts {
                stored: Some(state),
                ..fresh()
            };
            assert_eq!(decide(&facts), CheckoutStep::InvalidState, "{state:?}");
        }
    }
}

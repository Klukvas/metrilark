//! The plan interface tenancy budgets read (ADR-0003 п. 8, ADR-0004 п. 2а).
//!
//! [`StubPlan`] of ticket 1-05 knows only «trial» and «no subscription»;
//! [`RealPlan`] of 4-04 also reads the billing state, so an organization with
//! an active subscription gets its budget. Callers depend on the trait.

/// Subscription standing of an organization as tenancy sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    Trial,
    NoSubscription,
    /// `active`, or `past_due` within its grace (ADR-0004 п. 2а).
    Subscribed,
}

/// Invitation letters a day for an organization with an active subscription.
pub const INVITATIONS_PER_DAY_SUBSCRIBED: u32 = 20;
/// The same without one, trial included (ADR-0003 п. 8, «Приглашения и организации»).
pub const INVITATIONS_PER_DAY_UNSUBSCRIBED: u32 = 10;

/// What an organization deletion asks of the subscription (ADR-0007 п. 6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubscriptionCall {
    Untouched,
    CancelAtPeriodEnd,
    Resume,
}

pub trait PlanInterface: std::fmt::Debug + Send + Sync {
    /// Operator-only internal organizations never start a trial.
    fn is_internal(&self) -> bool {
        false
    }

    /// Standing of an organization being created. `trial_used` is whether its
    /// creator already spent the one trial (`user.trial_used_at`).
    fn standing_for_new_organization(&self, trial_used: bool) -> Standing;

    /// Standing of an existing organization; `trial_eligible` is its stored flag.
    fn standing(&self, trial_eligible: bool) -> Standing;

    /// Standing with the organization's `organization_billing_state.billing_state`
    /// known. A plan without subscriptions ignores it.
    fn standing_in(&self, trial_eligible: bool, _billing_state: &str) -> Standing {
        self.standing(trial_eligible)
    }

    /// Daily invitation-letter budget of the organization.
    fn invitations_per_day(&self, standing: Standing) -> u32;

    /// The request of an organization deletion: `cancel_at_period_end` only for
    /// a subscription the owner has not cancelled already.
    fn on_deletion_requested(&self, standing: Standing) -> SubscriptionCall;

    /// The cancel of an organization deletion resumes only what the deletion
    /// itself set (`deletion_job.subscription_cancel_by_deletion`, N3-13).
    fn on_deletion_cancelled(&self, cancel_set_by_deletion: bool) -> SubscriptionCall;
}

/// Until 4-04 nobody has a subscription: the first organization of a user is a
/// trial, every later one starts without a subscription.
#[derive(Debug, Clone, Copy, Default)]
pub struct StubPlan;

impl PlanInterface for StubPlan {
    fn standing_for_new_organization(&self, trial_used: bool) -> Standing {
        if trial_used {
            Standing::NoSubscription
        } else {
            Standing::Trial
        }
    }

    fn standing(&self, trial_eligible: bool) -> Standing {
        self.standing_for_new_organization(!trial_eligible)
    }

    fn invitations_per_day(&self, standing: Standing) -> u32 {
        letters_per_day(standing)
    }

    /// The stub never reports a subscription, so it never has one to cancel.
    fn on_deletion_requested(&self, _standing: Standing) -> SubscriptionCall {
        SubscriptionCall::Untouched
    }

    fn on_deletion_cancelled(&self, cancel_set_by_deletion: bool) -> SubscriptionCall {
        resume_if_set(cancel_set_by_deletion)
    }
}

/// The plan of ticket 4-04: the same trial rules as [`StubPlan`], plus the
/// standing of an active subscription. The calls it returns are sent by the
/// provider outbox (4-04 S11); `lifecycle_schedule` already sets the flag.
#[derive(Debug, Clone, Copy, Default)]
pub struct RealPlan;

impl PlanInterface for RealPlan {
    fn standing_for_new_organization(&self, trial_used: bool) -> Standing {
        StubPlan.standing_for_new_organization(trial_used)
    }

    fn standing(&self, trial_eligible: bool) -> Standing {
        StubPlan.standing(trial_eligible)
    }

    /// `trial_eligible` is not needed: the view already says `trialing`.
    fn standing_in(&self, _trial_eligible: bool, billing_state: &str) -> Standing {
        match billing_state {
            "active" | "past_due" => Standing::Subscribed,
            "trialing" => Standing::Trial,
            _ => Standing::NoSubscription,
        }
    }

    fn invitations_per_day(&self, standing: Standing) -> u32 {
        letters_per_day(standing)
    }

    /// A renewing subscription stops renewing with the deletion request
    /// (ADR-0007 п. 6); whether it already stopped, `lifecycle_schedule` knows.
    fn on_deletion_requested(&self, standing: Standing) -> SubscriptionCall {
        match standing {
            Standing::Subscribed => SubscriptionCall::CancelAtPeriodEnd,
            Standing::Trial | Standing::NoSubscription => SubscriptionCall::Untouched,
        }
    }

    fn on_deletion_cancelled(&self, cancel_set_by_deletion: bool) -> SubscriptionCall {
        resume_if_set(cancel_set_by_deletion)
    }
}

fn letters_per_day(standing: Standing) -> u32 {
    match standing {
        Standing::Subscribed => INVITATIONS_PER_DAY_SUBSCRIBED,
        Standing::Trial | Standing::NoSubscription => INVITATIONS_PER_DAY_UNSUBSCRIBED,
    }
}

/// A deletion cancel resumes only what the deletion itself set (N3-13).
fn resume_if_set(cancel_set_by_deletion: bool) -> SubscriptionCall {
    if cancel_set_by_deletion {
        SubscriptionCall::Resume
    } else {
        SubscriptionCall::Untouched
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_first_organization_gets_the_trial() {
        let plan = StubPlan;
        assert_eq!(plan.standing_for_new_organization(false), Standing::Trial);
        assert_eq!(
            plan.standing_for_new_organization(true),
            Standing::NoSubscription
        );
        assert_eq!(plan.standing(true), Standing::Trial);
        assert_eq!(plan.standing(false), Standing::NoSubscription);
    }

    #[test]
    fn a_deletion_cancel_without_the_flag_leaves_the_subscription_alone() {
        let plan = StubPlan;
        for standing in [Standing::Trial, Standing::NoSubscription] {
            assert_eq!(
                plan.on_deletion_requested(standing),
                SubscriptionCall::Untouched
            );
        }
        assert_eq!(
            plan.on_deletion_cancelled(false),
            SubscriptionCall::Untouched
        );
        assert_eq!(plan.on_deletion_cancelled(true), SubscriptionCall::Resume);
    }

    #[test]
    fn real_plan_reads_the_billing_state() {
        let plan = RealPlan;
        let rows = [
            ("active", false, Standing::Subscribed, 20),
            ("past_due", true, Standing::Subscribed, 20),
            ("trialing", true, Standing::Trial, 10),
            ("pending", true, Standing::NoSubscription, 10),
            ("canceled", false, Standing::NoSubscription, 10),
            ("none", true, Standing::NoSubscription, 10),
            ("internal", false, Standing::NoSubscription, 10),
        ];
        for (state, eligible, standing, letters) in rows {
            assert_eq!(plan.standing_in(eligible, state), standing, "{state}");
            assert_eq!(plan.invitations_per_day(standing), letters, "{state}");
        }
        assert_eq!(
            plan.on_deletion_requested(Standing::Subscribed),
            SubscriptionCall::CancelAtPeriodEnd
        );
        assert_eq!(
            plan.on_deletion_requested(Standing::Trial),
            SubscriptionCall::Untouched
        );
        assert_eq!(plan.on_deletion_cancelled(true), SubscriptionCall::Resume);
        assert_eq!(
            plan.on_deletion_cancelled(false),
            SubscriptionCall::Untouched
        );
        assert_eq!(plan.standing_for_new_organization(false), Standing::Trial);
        assert_eq!(StubPlan.standing_in(true, "active"), Standing::Trial);
    }

    #[test]
    fn without_a_subscription_the_invitation_budget_is_ten() {
        let plan = StubPlan;
        for standing in [Standing::Trial, Standing::NoSubscription] {
            assert_eq!(plan.invitations_per_day(standing), 10);
        }
    }
}

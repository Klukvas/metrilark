//! Which provider subscription a `checkout.completed` may bind (5-01 live
//! pass, probe group 4). A completion binds the subscription it names when
//! the organization holds no live one: a first bind, whatever the event id
//! and whether this event or an earlier try closed the checkout. It never
//! moves a reference another organization holds, and never replaces a live
//! binding. Both checks read rows the organization lock already guards; a
//! concurrent bind of one reference by two organizations needs a unique
//! index on (`provider`, `provider_ref`), which no migration adds yet.
use super::apply;
use crate::auth::transaction::Tx;
use crate::tenancy::TenancyError;
use metrilark_billing::state::{StoredState, SubscriptionRow};
use metrilark_billing::webhook::{EventKind, ProviderRef};
use uuid::Uuid;

/// What becomes of a `checkout.completed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Verdict {
    /// Close the checkout and apply the event as before.
    Apply,
    /// The live subscription already is the one the event names, plan
    /// included: a late webhook after the reconciliation closed the checkout
    /// (decisions 4-04 fetch_checkout). Recorded, nothing written.
    AlreadyBound,
    /// A provider defect or a leaked signing key: recorded, nothing written.
    Refused(Refusal),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Refusal {
    /// The reference is bound to another organization.
    BoundElsewhere,
    /// The organization's live subscription carries another reference or
    /// another plan.
    Rebind,
}

impl Refusal {
    pub(super) const fn code(self) -> &'static str {
        match self {
            Self::BoundElsewhere => "billing_webhook_subscription_bound_elsewhere",
            Self::Rebind => "billing_webhook_subscription_rebind_refused",
        }
    }

    /// The same refusal met by the reconciliation's checkout sweep.
    pub(super) const fn reconcile_code(self) -> &'static str {
        match self {
            Self::BoundElsewhere => "billing_reconcile_checkout_bound_elsewhere",
            Self::Rebind => "billing_reconcile_checkout_rebind_refused",
        }
    }
}

pub(super) const ALREADY_BOUND_CODE: &str = "billing_webhook_completion_already_bound";

/// The verdict on `kind` for `organization`, whose row `stored` was read
/// under its lock. Anything but a completion is applied as before.
pub(super) async fn judge(
    tx: &mut Tx<'_>,
    provider: &str,
    organization: Uuid,
    stored: Option<&SubscriptionRow>,
    kind: &EventKind,
) -> Result<Verdict, TenancyError> {
    let EventKind::CheckoutCompleted {
        subscription_ref,
        plan_id,
        ..
    } = kind
    else {
        return Ok(Verdict::Apply);
    };
    let holder = apply::holder(tx, provider, subscription_ref).await?;
    Ok(verdict(
        holder,
        organization,
        stored,
        subscription_ref,
        plan_id,
    ))
}

/// Whether the provider's snapshot of `subscription_ref` may be written over
/// `stored` (the stale path's second transaction, after the provider call).
/// The plan is the provider's truth for the subscription the row already
/// carries, so only the reference is compared: a snapshot of a reference
/// another organization holds, or of another reference than a live row's,
/// is refused.
pub(super) async fn snapshot_refusal(
    tx: &mut Tx<'_>,
    provider: &str,
    organization: Uuid,
    stored: Option<&SubscriptionRow>,
    subscription_ref: &ProviderRef,
) -> Result<Option<Refusal>, TenancyError> {
    let holder = apply::holder(tx, provider, subscription_ref).await?;
    Ok(refuses_snapshot(
        holder,
        organization,
        stored,
        subscription_ref,
    ))
}

fn refuses_snapshot(
    holder: Option<Uuid>,
    organization: Uuid,
    stored: Option<&SubscriptionRow>,
    subscription_ref: &ProviderRef,
) -> Option<Refusal> {
    if held_by_other(holder, organization) {
        return Some(Refusal::BoundElsewhere);
    }
    let live = stored.filter(|row| is_live(row.state))?;
    (live.provider_ref.as_ref() != Some(subscription_ref)).then_some(Refusal::Rebind)
}

fn verdict(
    holder: Option<Uuid>,
    organization: Uuid,
    stored: Option<&SubscriptionRow>,
    subscription_ref: &ProviderRef,
    plan_id: &str,
) -> Verdict {
    if held_by_other(holder, organization) {
        return Verdict::Refused(Refusal::BoundElsewhere);
    }
    // createCheckout refuses while a row is live (`checkout::holds_subscription`),
    // so a live row here was bound by this checkout or by nothing a checkout opened.
    let Some(live) = stored.filter(|row| is_live(row.state)) else {
        return Verdict::Apply;
    };
    if live.provider_ref.as_ref() == Some(subscription_ref) && live.plan_id == plan_id {
        Verdict::AlreadyBound
    } else {
        Verdict::Refused(Refusal::Rebind)
    }
}

fn held_by_other(holder: Option<Uuid>, organization: Uuid) -> bool {
    holder.is_some_and(|holder| holder != organization)
}

fn is_live(state: StoredState) -> bool {
    !matches!(state, StoredState::Canceled)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(value: &str) -> ProviderRef {
        ProviderRef::try_from(value.to_owned()).expect("ref")
    }

    fn row(state: StoredState, subscription_ref: &str, plan_id: &str) -> SubscriptionRow {
        SubscriptionRow {
            plan_id: plan_id.into(),
            state,
            provider_ref: Some(reference(subscription_ref)),
            past_due_since: None,
            current_period_end: None,
            canceled_at: None,
            cancel_at_period_end: false,
            scheduled_plan_id: None,
        }
    }

    #[test]
    fn a_first_bind_is_applied_whatever_closed_the_checkout() {
        let org = Uuid::new_v4();
        let sub = reference("sub_2");
        assert_eq!(verdict(None, org, None, &sub, "paid_1m"), Verdict::Apply);
        let canceled = row(StoredState::Canceled, "sub_1", "paid_1m");
        assert_eq!(
            verdict(Some(org), org, Some(&canceled), &sub, "paid_5m"),
            Verdict::Apply
        );
    }

    #[test]
    fn the_same_live_binding_is_already_bound() {
        let org = Uuid::new_v4();
        let live = row(StoredState::Active, "sub_1", "paid_1m");
        assert_eq!(
            verdict(Some(org), org, Some(&live), &reference("sub_1"), "paid_1m"),
            Verdict::AlreadyBound
        );
    }

    #[test]
    fn another_reference_or_plan_over_a_live_binding_is_refused() {
        let org = Uuid::new_v4();
        for state in [
            StoredState::Active,
            StoredState::PastDue,
            StoredState::Pending,
        ] {
            let live = row(state, "sub_1", "paid_1m");
            assert_eq!(
                verdict(None, org, Some(&live), &reference("sub_2"), "paid_1m"),
                Verdict::Refused(Refusal::Rebind),
                "{state:?}"
            );
            assert_eq!(
                verdict(Some(org), org, Some(&live), &reference("sub_1"), "paid_5m"),
                Verdict::Refused(Refusal::Rebind),
                "{state:?}"
            );
        }
    }

    #[test]
    fn a_snapshot_never_replaces_a_live_reference() {
        let (org, other) = (Uuid::new_v4(), Uuid::new_v4());
        let sub = reference("sub_1");
        let live = row(StoredState::Active, "sub_1", "paid_1m");
        // The provider's plan for the row's own subscription is its truth.
        assert_eq!(refuses_snapshot(Some(org), org, Some(&live), &sub), None);
        assert_eq!(
            refuses_snapshot(None, org, Some(&live), &reference("sub_2")),
            Some(Refusal::Rebind)
        );
        let canceled = row(StoredState::Canceled, "sub_0", "paid_1m");
        assert_eq!(refuses_snapshot(None, org, Some(&canceled), &sub), None);
        assert_eq!(refuses_snapshot(None, org, None, &sub), None);
        assert_eq!(
            refuses_snapshot(Some(other), org, None, &sub),
            Some(Refusal::BoundElsewhere)
        );
    }

    #[test]
    fn a_reference_of_another_organization_is_refused() {
        let (org, other) = (Uuid::new_v4(), Uuid::new_v4());
        assert_eq!(
            verdict(Some(other), org, None, &reference("sub_1"), "paid_1m"),
            Verdict::Refused(Refusal::BoundElsewhere)
        );
    }
}

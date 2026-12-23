//! The plan catalog as the billing rules see it (`plan`, ADR-0004 п. 2, 2а).

use thiserror::Error;

/// Derived from the plan id the same way as `organization_plan_view.plan_kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanKind {
    Trial,
    Paid,
    Internal,
}

impl PlanKind {
    pub fn of(plan_id: &str) -> Self {
        match plan_id {
            "trial" => Self::Trial,
            "internal" => Self::Internal,
            _ => Self::Paid,
        }
    }
}

/// One `plan` row: what the rules read of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogPlan {
    pub id: String,
    /// Q; `None` only for `internal`.
    pub included_events: Option<i64>,
    pub self_serve: bool,
}

impl CatalogPlan {
    pub fn kind(&self) -> PlanKind {
        PlanKind::of(&self.id)
    }
}

/// Why a plan cannot be bought. Every reason is the same answer:
/// 422 `validation_failed`, `/plan_id` `not_allowed`.
#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum NotPurchasable {
    #[error("plan is not in the catalog")]
    NotInCatalog,
    /// `self_serve` of `trial` means self sign-up, not a purchase (решение
    /// координатора 2026-12-10, 4-04 S1 Q-trial).
    #[error("trial is not paid for")]
    Trial,
    #[error("internal is assigned by the operator CLI only")]
    Internal,
    #[error("plan is sold on request")]
    NotSelfServe,
}

/// A plan `createCheckout` and `changePlan` accept: a self-serve paid tier.
pub fn purchasable(plan: Option<&CatalogPlan>) -> Result<(), NotPurchasable> {
    let plan = plan.ok_or(NotPurchasable::NotInCatalog)?;
    match plan.kind() {
        PlanKind::Trial => Err(NotPurchasable::Trial),
        PlanKind::Internal => Err(NotPurchasable::Internal),
        PlanKind::Paid if !plan.self_serve || plan.included_events.is_none() => {
            Err(NotPurchasable::NotSelfServe)
        }
        PlanKind::Paid => Ok(()),
    }
}

#[cfg(test)]
pub(crate) fn plan(id: &str, included_events: Option<i64>, self_serve: bool) -> CatalogPlan {
    CatalogPlan {
        id: id.to_owned(),
        included_events,
        self_serve,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn purchasable_table() {
        let rows = [
            (None, Err(NotPurchasable::NotInCatalog)),
            (
                Some(plan("trial", Some(100_000), true)),
                Err(NotPurchasable::Trial),
            ),
            (
                Some(plan("internal", None, false)),
                Err(NotPurchasable::Internal),
            ),
            (
                Some(plan("paid_30m", Some(30_000_000), false)),
                Err(NotPurchasable::NotSelfServe),
            ),
            (Some(plan("paid_1m", Some(1_000_000), true)), Ok(())),
        ];
        for (plan, expected) in rows {
            assert_eq!(purchasable(plan.as_ref()), expected, "{plan:?}");
        }
    }

    #[test]
    fn kind_follows_the_plan_view() {
        assert_eq!(PlanKind::of("trial"), PlanKind::Trial);
        assert_eq!(PlanKind::of("internal"), PlanKind::Internal);
        assert_eq!(PlanKind::of("paid_100k"), PlanKind::Paid);
    }
}

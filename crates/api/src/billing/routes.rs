//! HTTP operation table of the billing routes (4-04). Who may call each one
//! is its row in `metrilark_control::authz::MATRIX`; a route and its row land
//! together (D-19).
use crate::http::Operation;
use axum::routing::MethodFilter;

const fn op(name: &'static str, path: &'static str) -> Operation {
    Operation {
        name,
        path,
        method: MethodFilter::GET,
        verb: "GET",
        authenticated: true,
    }
}

pub const BILLING_OPERATIONS: &[Operation] = &[
    op("listPlans", "/api/v1/plans"),
    op("getSubscription", "/api/v1/orgs/{org_id}/subscription"),
    op(
        "getCheckout",
        "/api/v1/orgs/{org_id}/subscription/checkouts/{checkout_id}",
    ),
    Operation {
        name: "createCheckout",
        path: "/api/v1/orgs/{org_id}/subscription/checkout",
        method: MethodFilter::POST,
        verb: "POST",
        authenticated: true,
    },
    op(
        "previewPlanChange",
        "/api/v1/orgs/{org_id}/subscription/change-preview",
    ),
    Operation {
        name: "changePlan",
        path: "/api/v1/orgs/{org_id}/subscription/change",
        method: MethodFilter::POST,
        verb: "POST",
        authenticated: true,
    },
    // Signed by the provider, not a session: the policy layer skips CSRF and
    // the cookie for it, so it has no MATRIX row (role `provider`).
    Operation {
        name: "receiveBillingWebhook",
        path: "/api/v1/billing/webhooks/{provider}",
        method: MethodFilter::POST,
        verb: "POST",
        authenticated: false,
    },
];

#[cfg(test)]
mod tests {
    use super::*;
    use metrilark_control::authz::{Requirement, Role, StepUp, rule_for};

    /// `x-required-role` and `x-step-up` of an operation in the contract.
    fn contract_role(operation: &str) -> (String, bool) {
        let contract = include_str!("../../../../docs/contracts/api.openapi.yaml");
        let mut lines = contract
            .lines()
            .skip_while(|line| *line != format!("      operationId: {operation}"))
            .skip(1)
            .take_while(|line| !line.starts_with("      operationId: "));
        let mut role = None;
        let mut step_up = false;
        for line in lines.by_ref() {
            if let Some(value) = line.strip_prefix("      x-required-role: ") {
                role = Some(value.to_owned());
            }
            step_up |= line == "      x-step-up: true";
        }
        (role.expect("x-required-role"), step_up)
    }

    #[test]
    fn billing_role_matrix_follows_openapi() {
        let (role, step_up) = contract_role("receiveBillingWebhook");
        assert_eq!((role.as_str(), step_up), ("provider", false));
        assert!(rule_for("receiveBillingWebhook").is_none());
        for op in BILLING_OPERATIONS.iter().filter(|op| op.authenticated) {
            let rule = rule_for(op.name).expect("MATRIX row");
            let (role, step_up) = contract_role(op.name);
            let expected = match role.as_str() {
                "authenticated" => Requirement::Authenticated,
                "owner" => Requirement::AtLeast(Role::Owner),
                other => panic!("{}: unexpected role {other}", op.name),
            };
            assert_eq!(rule.requirement, expected, "{}", op.name);
            assert_eq!(rule.step_up == StepUp::Never, !step_up, "{}", op.name);
            assert!(!rule.open_while_deleting, "{}", op.name);
            assert_eq!(op.authenticated, role != "anonymous", "{}", op.name);
        }
    }
}

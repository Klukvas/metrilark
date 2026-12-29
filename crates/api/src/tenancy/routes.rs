//! Routes of ticket 1-05. Who may call an organization route is the matrix row
//! of the same name in `metrilark_control::authz::MATRIX`; a test ties the two
//! lists. The two token routes of invitations are anonymous auth routes: the
//! token, not a role, admits the caller.
use crate::http::Operation;
use axum::routing::MethodFilter;

const fn op(
    name: &'static str,
    path: &'static str,
    method: MethodFilter,
    verb: &'static str,
) -> Operation {
    Operation {
        name,
        path,
        method,
        verb,
        authenticated: true,
    }
}
const fn anonymous(name: &'static str, path: &'static str) -> Operation {
    Operation {
        name,
        path,
        method: MethodFilter::POST,
        verb: "POST",
        authenticated: false,
    }
}

pub const INVITATION_TOKEN_OPERATIONS: &[Operation] = &[
    anonymous("lookupInvitation", "/api/auth/invitations/lookup"),
    anonymous("acceptInvitation", "/api/auth/invitations/accept"),
];

/// `deleteMe` lives on `/api/me` but is ticket 1-05's (ADR-0003 п. 16): a
/// session and step-up admit it, not a matrix row.
pub const ACCOUNT_OPERATIONS: &[Operation] =
    &[op("deleteMe", "/api/me", MethodFilter::DELETE, "DELETE")];

pub const TENANCY_OPERATIONS: &[Operation] = &[
    op(
        "requestProjectDeletion",
        "/api/v1/orgs/{org_id}/projects/{project_id}/deletion",
        MethodFilter::POST,
        "POST",
    ),
    op(
        "getProjectDeletion",
        "/api/v1/orgs/{org_id}/projects/{project_id}/deletion",
        MethodFilter::GET,
        "GET",
    ),
    op(
        "cancelProjectDeletion",
        "/api/v1/orgs/{org_id}/projects/{project_id}/deletion",
        MethodFilter::DELETE,
        "DELETE",
    ),
    op(
        "requestPropertyDeletion",
        "/api/v1/orgs/{org_id}/projects/{project_id}/property-deletions",
        MethodFilter::POST,
        "POST",
    ),
    op(
        "getPropertyDeletion",
        "/api/v1/orgs/{org_id}/projects/{project_id}/property-deletions/{property_deletion_id}",
        MethodFilter::GET,
        "GET",
    ),
    op(
        "listBackendKeys",
        "/api/v1/orgs/{org_id}/projects/{project_id}/keys",
        MethodFilter::GET,
        "GET",
    ),
    op(
        "createBackendKey",
        "/api/v1/orgs/{org_id}/projects/{project_id}/keys",
        MethodFilter::POST,
        "POST",
    ),
    op(
        "revokeBackendKey",
        "/api/v1/orgs/{org_id}/projects/{project_id}/keys/{key_id}",
        MethodFilter::DELETE,
        "DELETE",
    ),
    op(
        "createDiagnosticToken",
        "/api/v1/orgs/{org_id}/projects/{project_id}/diagnostics/token",
        MethodFilter::POST,
        "POST",
    ),
    op(
        "getDiagnostics",
        "/api/v1/orgs/{org_id}/projects/{project_id}/diagnostics",
        MethodFilter::GET,
        "GET",
    ),
    op(
        "listOrganizations",
        "/api/v1/orgs",
        MethodFilter::GET,
        "GET",
    ),
    op(
        "createOrganization",
        "/api/v1/orgs",
        MethodFilter::POST,
        "POST",
    ),
    op(
        "getOrganization",
        "/api/v1/orgs/{org_id}",
        MethodFilter::GET,
        "GET",
    ),
    op(
        "updateOrganization",
        "/api/v1/orgs/{org_id}",
        MethodFilter::PATCH,
        "PATCH",
    ),
    op(
        "transferOwnership",
        "/api/v1/orgs/{org_id}/transfer-ownership",
        MethodFilter::POST,
        "POST",
    ),
    op(
        "listMembers",
        "/api/v1/orgs/{org_id}/members",
        MethodFilter::GET,
        "GET",
    ),
    op(
        "updateMemberRole",
        "/api/v1/orgs/{org_id}/members/{user_id}",
        MethodFilter::PATCH,
        "PATCH",
    ),
    op(
        "removeMember",
        "/api/v1/orgs/{org_id}/members/{user_id}",
        MethodFilter::DELETE,
        "DELETE",
    ),
    op(
        "listAuditEvents",
        "/api/v1/orgs/{org_id}/audit",
        MethodFilter::GET,
        "GET",
    ),
    op(
        "listReadTokens",
        "/api/v1/orgs/{org_id}/read-tokens",
        MethodFilter::GET,
        "GET",
    ),
    op(
        "createReadToken",
        "/api/v1/orgs/{org_id}/read-tokens",
        MethodFilter::POST,
        "POST",
    ),
    op(
        "revokeReadToken",
        "/api/v1/orgs/{org_id}/read-tokens/{token_id}",
        MethodFilter::DELETE,
        "DELETE",
    ),
    op(
        "listInvitations",
        "/api/v1/orgs/{org_id}/invitations",
        MethodFilter::GET,
        "GET",
    ),
    op(
        "createInvitation",
        "/api/v1/orgs/{org_id}/invitations",
        MethodFilter::POST,
        "POST",
    ),
    op(
        "revokeInvitation",
        "/api/v1/orgs/{org_id}/invitations/{invitation_id}",
        MethodFilter::DELETE,
        "DELETE",
    ),
    op(
        "resendInvitation",
        "/api/v1/orgs/{org_id}/invitations/{invitation_id}/resend",
        MethodFilter::POST,
        "POST",
    ),
    op(
        "requestOrganizationDeletion",
        "/api/v1/orgs/{org_id}/deletion",
        MethodFilter::POST,
        "POST",
    ),
    op(
        "getOrganizationDeletion",
        "/api/v1/orgs/{org_id}/deletion",
        MethodFilter::GET,
        "GET",
    ),
    op(
        "cancelOrganizationDeletion",
        "/api/v1/orgs/{org_id}/deletion",
        MethodFilter::DELETE,
        "DELETE",
    ),
    op(
        "keepOrganizationData",
        "/api/v1/orgs/{org_id}/keep-data",
        MethodFilter::POST,
        "POST",
    ),
    op(
        "getUsage",
        "/api/v1/orgs/{org_id}/usage",
        MethodFilter::GET,
        "GET",
    ),
    op(
        "listProjects",
        "/api/v1/orgs/{org_id}/projects",
        MethodFilter::GET,
        "GET",
    ),
    op(
        "createProject",
        "/api/v1/orgs/{org_id}/projects",
        MethodFilter::POST,
        "POST",
    ),
    op(
        "getProject",
        "/api/v1/orgs/{org_id}/projects/{project_id}",
        MethodFilter::GET,
        "GET",
    ),
    op(
        "updateProject",
        "/api/v1/orgs/{org_id}/projects/{project_id}",
        MethodFilter::PATCH,
        "PATCH",
    ),
    op(
        "listEnvironments",
        "/api/v1/orgs/{org_id}/projects/{project_id}/environments",
        MethodFilter::GET,
        "GET",
    ),
    op(
        "getEnvironment",
        "/api/v1/orgs/{org_id}/projects/{project_id}/environments/{environment}",
        MethodFilter::GET,
        "GET",
    ),
    op(
        "updateEnvironment",
        "/api/v1/orgs/{org_id}/projects/{project_id}/environments/{environment}",
        MethodFilter::PATCH,
        "PATCH",
    ),
    op(
        "rotatePublicId",
        "/api/v1/orgs/{org_id}/projects/{project_id}/environments/{environment}/rotate-public-id",
        MethodFilter::POST,
        "POST",
    ),
    op(
        "getProjectSettings",
        "/api/v1/orgs/{org_id}/projects/{project_id}/settings",
        MethodFilter::GET,
        "GET",
    ),
    op(
        "updateProjectSettings",
        "/api/v1/orgs/{org_id}/projects/{project_id}/settings",
        MethodFilter::PATCH,
        "PATCH",
    ),
    op(
        "listGoals",
        "/api/v1/orgs/{org_id}/projects/{project_id}/goals",
        MethodFilter::GET,
        "GET",
    ),
    op(
        "createGoal",
        "/api/v1/orgs/{org_id}/projects/{project_id}/goals",
        MethodFilter::POST,
        "POST",
    ),
    op(
        "updateGoal",
        "/api/v1/orgs/{org_id}/projects/{project_id}/goals/{goal_id}",
        MethodFilter::PATCH,
        "PATCH",
    ),
    op(
        "deleteGoal",
        "/api/v1/orgs/{org_id}/projects/{project_id}/goals/{goal_id}",
        MethodFilter::DELETE,
        "DELETE",
    ),
    op(
        "listFunnels",
        "/api/v1/orgs/{org_id}/projects/{project_id}/funnels",
        MethodFilter::GET,
        "GET",
    ),
    op(
        "createFunnel",
        "/api/v1/orgs/{org_id}/projects/{project_id}/funnels",
        MethodFilter::POST,
        "POST",
    ),
    op(
        "getFunnel",
        "/api/v1/orgs/{org_id}/projects/{project_id}/funnels/{funnel_id}",
        MethodFilter::GET,
        "GET",
    ),
    op(
        "updateFunnel",
        "/api/v1/orgs/{org_id}/projects/{project_id}/funnels/{funnel_id}",
        MethodFilter::PATCH,
        "PATCH",
    ),
    op(
        "deleteFunnel",
        "/api/v1/orgs/{org_id}/projects/{project_id}/funnels/{funnel_id}",
        MethodFilter::DELETE,
        "DELETE",
    ),
    op(
        "listEventNames",
        "/api/v1/orgs/{org_id}/projects/{project_id}/event-names",
        MethodFilter::GET,
        "GET",
    ),
    op(
        "listPropertyKeys",
        "/api/v1/orgs/{org_id}/projects/{project_id}/properties",
        MethodFilter::GET,
        "GET",
    ),
];

#[cfg(test)]
mod tests {
    use super::*;
    use metrilark_control::authz::MATRIX;

    #[test]
    fn every_route_has_exactly_one_matrix_row_and_back() {
        let tenancy: std::collections::BTreeSet<_> =
            TENANCY_OPERATIONS.iter().map(|o| o.name).collect();
        let reports: std::collections::BTreeSet<_> = crate::reports::REPORT_OPERATIONS
            .iter()
            .map(|o| o.name)
            .collect();
        // The provider webhook is signed, not admitted: no MATRIX row.
        let billing: std::collections::BTreeSet<_> = crate::billing::BILLING_OPERATIONS
            .iter()
            .filter(|o| o.authenticated)
            .map(|o| o.name)
            .collect();
        let exports: std::collections::BTreeSet<_> = crate::exports::EXPORT_OPERATIONS
            .iter()
            .map(|o| o.name)
            .collect();
        assert!(tenancy.is_disjoint(&reports));
        assert!(billing.is_disjoint(&tenancy) && billing.is_disjoint(&reports));
        assert!(exports.iter().all(|name| !tenancy.contains(name)
            && !reports.contains(name)
            && !billing.contains(name)));
        let routes: std::collections::BTreeSet<_> = tenancy
            .iter()
            .chain(reports.iter())
            .chain(billing.iter())
            .chain(exports.iter())
            .copied()
            .collect();
        let rows: std::collections::BTreeSet<_> = MATRIX.iter().map(|r| r.operation).collect();
        assert_eq!(
            routes.len(),
            TENANCY_OPERATIONS.len()
                + crate::reports::REPORT_OPERATIONS.len()
                + billing.len()
                + crate::exports::EXPORT_OPERATIONS.len()
        );
        assert_eq!(routes, rows);
        let auth: std::collections::BTreeSet<_> =
            crate::http::OPERATIONS.iter().map(|o| o.name).collect();
        assert!(routes.is_disjoint(&auth));
        let token: std::collections::BTreeSet<_> =
            INVITATION_TOKEN_OPERATIONS.iter().map(|o| o.name).collect();
        assert!(token.is_disjoint(&routes) && token.is_disjoint(&auth));
        let account: std::collections::BTreeSet<_> =
            ACCOUNT_OPERATIONS.iter().map(|o| o.name).collect();
        assert!(account.is_disjoint(&routes) && account.is_disjoint(&auth));
        assert!(INVITATION_TOKEN_OPERATIONS.iter().all(|o| !o.authenticated));
    }
}

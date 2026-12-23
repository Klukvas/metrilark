//! HTTP operation table of the export routes (4-06 S9, S12). Who may call each
//! one is its row in `metrilark_control::authz::MATRIX`; a route and its row
//! land together.
use crate::http::Operation;
use axum::routing::MethodFilter;

pub const EXPORT_OPERATIONS: &[Operation] = &[
    Operation {
        name: "createExport",
        path: "/api/v1/orgs/{org_id}/projects/{project_id}/exports",
        method: MethodFilter::POST,
        verb: "POST",
        authenticated: true,
    },
    Operation {
        name: "listExports",
        path: "/api/v1/orgs/{org_id}/exports",
        method: MethodFilter::GET,
        verb: "GET",
        authenticated: true,
    },
    Operation {
        name: "getExport",
        path: "/api/v1/orgs/{org_id}/exports/{export_id}",
        method: MethodFilter::GET,
        verb: "GET",
        authenticated: true,
    },
    Operation {
        name: "downloadExport",
        path: "/api/v1/orgs/{org_id}/exports/{export_id}/file",
        method: MethodFilter::GET,
        verb: "GET",
        authenticated: true,
    },
];

#[cfg(test)]
mod tests {
    use super::*;
    use metrilark_control::authz::{Requirement, Role, StepUp, rule_for};

    /// `x-required-role`, `x-step-up` and the path of an operation in the contract.
    fn contract(operation: &str) -> (String, bool, String) {
        let contract = include_str!("../../../../docs/contracts/api.openapi.yaml");
        let mut path = String::new();
        let mut lines = contract.lines();
        for line in lines.by_ref() {
            if line.starts_with("  /") && line.ends_with(':') {
                path = line.trim().trim_end_matches(':').to_owned();
            }
            if line == format!("      operationId: {operation}") {
                break;
            }
        }
        let mut role = None;
        let mut step_up = false;
        for line in lines.take_while(|line| !line.starts_with("      operationId: ")) {
            if let Some(value) = line.strip_prefix("      x-required-role: ") {
                role = Some(value.to_owned());
            }
            step_up |= line == "      x-step-up: true";
        }
        (role.expect("x-required-role"), step_up, path)
    }

    #[test]
    fn export_role_matrix_follows_openapi() {
        for op in EXPORT_OPERATIONS {
            let rule = rule_for(op.name).expect("MATRIX row");
            let (role, step_up, path) = contract(op.name);
            let required = Role::parse(&role).expect("an organization role");
            assert_eq!(
                rule.requirement,
                Requirement::AtLeast(required),
                "{}",
                op.name
            );
            assert_eq!(rule.step_up == StepUp::Never, !step_up, "{}", op.name);
            assert!(!rule.open_while_deleting, "{}", op.name);
            assert_eq!(format!("/api{path}"), op.path, "{}", op.name);
            assert!(op.authenticated, "{}", op.name);
        }
    }
}

//! The role matrix of organization routes, in one table.
//!
//! Check order (contracts/README «Решения 0-14», ADR-0003 п. 6): session → CSRF →
//! membership → organization state → role → object → project state → step-up.
//! Session and CSRF belong to the HTTP layer; [`Rule::admit`] covers membership,
//! organization state and role; the object check is the caller's; step-up is
//! [`Rule::needs_step_up`], asked last.

/// Roles in an organization, ordered by power: owner ⊃ admin ⊃ viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    Viewer,
    Admin,
    Owner,
}
impl Role {
    pub const ALL: [Role; 3] = [Role::Owner, Role::Admin, Role::Viewer];
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Owner => "owner",
            Role::Admin => "admin",
            Role::Viewer => "viewer",
        }
    }
    pub fn parse(value: &str) -> Option<Role> {
        Role::ALL.into_iter().find(|role| role.as_str() == value)
    }
}

/// Who may call an operation (`x-required-role` in OpenAPI).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Requirement {
    /// Any session; the operation is not scoped to one organization.
    Authenticated,
    /// The caller's role in the organization of the path is at least this one.
    AtLeast(Role),
    /// An owner acts on anyone; any member acts on themselves.
    OwnerOrSelf,
}

/// When an operation needs a step-up not older than 10 minutes (ADR-0003 п. 11).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepUp {
    Never,
    Always,
    /// `x-step-up-condition: granting-admin-or-owner`: only when the new role is
    /// admin or owner and above the current one. Demotion is a protective action.
    WhenGranting,
    /// `x-step-up-condition: plan-upgrade-or-cancel` (решение координатора
    /// 2026-12-10 (4-12)): only an upgrade, which charges the saved card at
    /// once, and a cancel, which stops ingestion at the period end.
    WhenUpgradingOrCanceling,
}

/// Effective organization state for access. A registry hold answers like
/// `deleting.*`; a deleted or unknown organization is indistinguishable from a
/// foreign one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrgState {
    Active,
    Deleting,
    Gone,
}
impl OrgState {
    pub fn from_lifecycle(lifecycle_state: &str, held: bool) -> OrgState {
        match lifecycle_state {
            "deleted" => OrgState::Gone,
            "active" if !held => OrgState::Active,
            _ => OrgState::Deleting,
        }
    }
}

/// What the caller is, as far as the matrix needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Facts {
    pub role: Option<Role>,
    pub state: OrgState,
    /// The path names the caller (`removeMember` on oneself).
    pub acting_on_self: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Denial {
    /// 403 `not_member`: not a member, no such organization, or a deleted one.
    NotMember,
    /// 409 `organization_deleting`.
    OrganizationDeleting,
    /// 403 `insufficient_role` with `details.required_role`.
    InsufficientRole(Role),
}

/// One row of the matrix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rule {
    pub operation: &'static str,
    pub requirement: Requirement,
    pub step_up: StepUp,
    /// Only `…/deletion` itself stays open in `deleting.*` (ADR-0003 п. 6).
    pub open_while_deleting: bool,
}

const fn rule(operation: &'static str, requirement: Requirement, step_up: StepUp) -> Rule {
    Rule {
        operation,
        requirement,
        step_up,
        open_while_deleting: false,
    }
}

/// `…/deletion` stays open in `deleting.*`: GET, a repeated POST and DELETE.
const fn deletion_rule(operation: &'static str, required: Role, step_up: StepUp) -> Rule {
    Rule {
        operation,
        requirement: Requirement::AtLeast(required),
        step_up,
        open_while_deleting: true,
    }
}

/// Every organization operation the API serves. A route without a row here is
/// refused by the API, so the matrix cannot silently miss one.
pub const MATRIX: &[Rule] = &[
    rule(
        "requestProjectDeletion",
        Requirement::AtLeast(Role::Admin),
        StepUp::Always,
    ),
    rule(
        "getProjectDeletion",
        Requirement::AtLeast(Role::Viewer),
        StepUp::Never,
    ),
    rule(
        "cancelProjectDeletion",
        Requirement::AtLeast(Role::Admin),
        StepUp::Never,
    ),
    rule(
        "requestPropertyDeletion",
        Requirement::AtLeast(Role::Admin),
        StepUp::Always,
    ),
    rule(
        "getPropertyDeletion",
        Requirement::AtLeast(Role::Viewer),
        StepUp::Never,
    ),
    rule(
        "listBackendKeys",
        Requirement::AtLeast(Role::Admin),
        StepUp::Never,
    ),
    rule(
        "createBackendKey",
        Requirement::AtLeast(Role::Admin),
        StepUp::Always,
    ),
    rule(
        "revokeBackendKey",
        Requirement::AtLeast(Role::Admin),
        StepUp::Never,
    ),
    rule(
        "createDiagnosticToken",
        Requirement::AtLeast(Role::Admin),
        StepUp::Never,
    ),
    rule(
        "getDiagnostics",
        Requirement::AtLeast(Role::Viewer),
        StepUp::Never,
    ),
    rule(
        "listProjects",
        Requirement::AtLeast(Role::Viewer),
        StepUp::Never,
    ),
    rule(
        "createProject",
        Requirement::AtLeast(Role::Admin),
        StepUp::Never,
    ),
    rule(
        "getProject",
        Requirement::AtLeast(Role::Viewer),
        StepUp::Never,
    ),
    rule(
        "updateProject",
        Requirement::AtLeast(Role::Admin),
        StepUp::Never,
    ),
    rule(
        "listEnvironments",
        Requirement::AtLeast(Role::Viewer),
        StepUp::Never,
    ),
    rule(
        "getEnvironment",
        Requirement::AtLeast(Role::Viewer),
        StepUp::Never,
    ),
    rule(
        "updateEnvironment",
        Requirement::AtLeast(Role::Admin),
        StepUp::Never,
    ),
    rule(
        "rotatePublicId",
        Requirement::AtLeast(Role::Admin),
        StepUp::Never,
    ),
    rule(
        "getProjectSettings",
        Requirement::AtLeast(Role::Viewer),
        StepUp::Never,
    ),
    rule(
        "updateProjectSettings",
        Requirement::AtLeast(Role::Admin),
        StepUp::Never,
    ),
    rule(
        "listOrganizations",
        Requirement::Authenticated,
        StepUp::Never,
    ),
    rule(
        "createOrganization",
        Requirement::Authenticated,
        StepUp::Never,
    ),
    rule(
        "getOrganization",
        Requirement::AtLeast(Role::Viewer),
        StepUp::Never,
    ),
    rule(
        "updateOrganization",
        Requirement::AtLeast(Role::Owner),
        StepUp::Never,
    ),
    rule(
        "transferOwnership",
        Requirement::AtLeast(Role::Owner),
        StepUp::Always,
    ),
    rule(
        "listMembers",
        Requirement::AtLeast(Role::Viewer),
        StepUp::Never,
    ),
    rule(
        "updateMemberRole",
        Requirement::AtLeast(Role::Owner),
        StepUp::WhenGranting,
    ),
    rule("removeMember", Requirement::OwnerOrSelf, StepUp::Never),
    rule(
        "listAuditEvents",
        Requirement::AtLeast(Role::Owner),
        StepUp::Never,
    ),
    // ADR-0013: a member manages only their own tokens, which read what a
    // viewer reads, so every role has them.
    rule(
        "listReadTokens",
        Requirement::AtLeast(Role::Viewer),
        StepUp::Never,
    ),
    rule(
        "createReadToken",
        Requirement::AtLeast(Role::Viewer),
        StepUp::Always,
    ),
    rule(
        "revokeReadToken",
        Requirement::AtLeast(Role::Viewer),
        StepUp::Never,
    ),
    rule(
        "listInvitations",
        Requirement::AtLeast(Role::Owner),
        StepUp::Never,
    ),
    rule(
        "createInvitation",
        Requirement::AtLeast(Role::Owner),
        StepUp::WhenGranting,
    ),
    rule(
        "revokeInvitation",
        Requirement::AtLeast(Role::Owner),
        StepUp::Never,
    ),
    rule(
        "resendInvitation",
        Requirement::AtLeast(Role::Owner),
        StepUp::Never,
    ),
    deletion_rule("requestOrganizationDeletion", Role::Owner, StepUp::Always),
    deletion_rule("getOrganizationDeletion", Role::Viewer, StepUp::Never),
    // A protective action: no step-up (ADR-0003 п. 11).
    deletion_rule("cancelOrganizationDeletion", Role::Owner, StepUp::Never),
    rule(
        "keepOrganizationData",
        Requirement::AtLeast(Role::Owner),
        StepUp::Never,
    ),
    // Usage screen — ticket 3-11 (ADR-0004 п. 11): any member reads it.
    rule(
        "getUsage",
        Requirement::AtLeast(Role::Viewer),
        StepUp::Never,
    ),
    // Report / registry cabinet routes — ticket 3-04 (approve/deny handlers in S5).
    rule(
        "listDimensions",
        Requirement::AtLeast(Role::Viewer),
        StepUp::Never,
    ),
    rule(
        "getOverviewReport",
        Requirement::AtLeast(Role::Viewer),
        StepUp::Never,
    ),
    rule(
        "getBreakdownReport",
        Requirement::AtLeast(Role::Viewer),
        StepUp::Never,
    ),
    rule(
        "approvePropertyKey",
        Requirement::AtLeast(Role::Admin),
        StepUp::Never,
    ),
    rule(
        "denyPropertyKey",
        Requirement::AtLeast(Role::Admin),
        StepUp::Never,
    ),
    // Goals / funnels + report stubs — ticket 3-05 S2.
    rule(
        "listGoals",
        Requirement::AtLeast(Role::Viewer),
        StepUp::Never,
    ),
    rule(
        "createGoal",
        Requirement::AtLeast(Role::Admin),
        StepUp::Never,
    ),
    rule(
        "updateGoal",
        Requirement::AtLeast(Role::Admin),
        StepUp::Never,
    ),
    rule(
        "deleteGoal",
        Requirement::AtLeast(Role::Admin),
        StepUp::Never,
    ),
    rule(
        "listFunnels",
        Requirement::AtLeast(Role::Viewer),
        StepUp::Never,
    ),
    rule(
        "createFunnel",
        Requirement::AtLeast(Role::Admin),
        StepUp::Never,
    ),
    rule(
        "getFunnel",
        Requirement::AtLeast(Role::Viewer),
        StepUp::Never,
    ),
    rule(
        "updateFunnel",
        Requirement::AtLeast(Role::Admin),
        StepUp::Never,
    ),
    rule(
        "deleteFunnel",
        Requirement::AtLeast(Role::Admin),
        StepUp::Never,
    ),
    rule(
        "getGoalsReport",
        Requirement::AtLeast(Role::Viewer),
        StepUp::Never,
    ),
    rule(
        "getFunnelReport",
        Requirement::AtLeast(Role::Viewer),
        StepUp::Never,
    ),
    // Goal/funnel editor name suggestions — ticket 3-05 S5 (ADR-0006 п. 8).
    rule(
        "listEventNames",
        Requirement::AtLeast(Role::Viewer),
        StepUp::Never,
    ),
    // Property key registry read — 3-04 debt, mounted with the 4-02/4-03 backend gaps.
    rule(
        "listPropertyKeys",
        Requirement::AtLeast(Role::Viewer),
        StepUp::Never,
    ),
    // Time series — ticket 3-10 S1.
    rule(
        "getTimeseriesReport",
        Requirement::AtLeast(Role::Viewer),
        StepUp::Never,
    ),
    // Range estimate — ticket 3-10 S5.
    rule(
        "getRangeEstimate",
        Requirement::AtLeast(Role::Viewer),
        StepUp::Never,
    ),
    // Realtime — ticket 3-10 S6.
    rule(
        "getRealtimeReport",
        Requirement::AtLeast(Role::Viewer),
        StepUp::Never,
    ),
    // Portfolio of the organization's active projects — ticket 3-10 S7.
    rule(
        "getPortfolioReport",
        Requirement::AtLeast(Role::Viewer),
        StepUp::Never,
    ),
    // Billing reads — ticket 4-04 S7. A row lands with its route (D-19).
    rule("listPlans", Requirement::Authenticated, StepUp::Never),
    rule(
        "getSubscription",
        Requirement::AtLeast(Role::Owner),
        StepUp::Never,
    ),
    rule(
        "getCheckout",
        Requirement::AtLeast(Role::Owner),
        StepUp::Never,
    ),
    // Payment mutations — 4-04 S8. No step-up: the provider page confirms
    // the payment (ADR-0003 п. 11).
    rule(
        "createCheckout",
        Requirement::AtLeast(Role::Owner),
        StepUp::Never,
    ),
    // Plan changes — 4-04 S9. The preview changes nothing; a downgrade, a
    // resume and dropping a scheduled downgrade are protective.
    rule(
        "previewPlanChange",
        Requirement::AtLeast(Role::Owner),
        StepUp::Never,
    ),
    rule(
        "changePlan",
        Requirement::AtLeast(Role::Owner),
        StepUp::WhenUpgradingOrCanceling,
    ),
    // Exports — 4-06 S9, S12: any member starts one and sees and downloads
    // only their own jobs; the creator check is the object check of the handler.
    rule(
        "createExport",
        Requirement::AtLeast(Role::Viewer),
        StepUp::Never,
    ),
    rule(
        "listExports",
        Requirement::AtLeast(Role::Viewer),
        StepUp::Never,
    ),
    rule(
        "getExport",
        Requirement::AtLeast(Role::Viewer),
        StepUp::Never,
    ),
    rule(
        "downloadExport",
        Requirement::AtLeast(Role::Viewer),
        StepUp::Never,
    ),
];

pub fn rule_for(operation: &str) -> Option<&'static Rule> {
    MATRIX.iter().find(|rule| rule.operation == operation)
}

impl Rule {
    pub fn org_scoped(&self) -> bool {
        self.requirement != Requirement::Authenticated
    }

    /// Membership → organization state → role. Returns the caller's role.
    pub fn admit(&self, facts: Facts) -> Result<Role, Denial> {
        let role = facts.role.ok_or(Denial::NotMember)?;
        match facts.state {
            OrgState::Gone => return Err(Denial::NotMember),
            OrgState::Deleting if !self.open_while_deleting => {
                return Err(Denial::OrganizationDeleting);
            }
            _ => {}
        }
        let required = match self.requirement {
            Requirement::Authenticated => return Ok(role),
            Requirement::AtLeast(required) => required,
            Requirement::OwnerOrSelf if facts.acting_on_self => return Ok(role),
            Requirement::OwnerOrSelf => Role::Owner,
        };
        if role >= required {
            Ok(role)
        } else {
            Err(Denial::InsufficientRole(required))
        }
    }

    /// Asked last, after the object is known: `from` is the target's current
    /// role, `to` the role the operation gives it.
    pub fn needs_step_up(&self, from: Option<Role>, to: Option<Role>) -> bool {
        match self.step_up {
            StepUp::Never => false,
            StepUp::Always => true,
            StepUp::WhenGranting => {
                to.is_some_and(|to| to >= Role::Admin && from.is_none_or(|from| to > from))
            }
            // Not a role change: a caller without the plan answer is refused.
            StepUp::WhenUpgradingOrCanceling => true,
        }
    }

    /// Step-up of a plan change, asked last: `upgrade_or_cancel` is what the
    /// change is. A rule of another condition fails closed.
    pub fn needs_plan_step_up(&self, upgrade_or_cancel: bool) -> bool {
        match self.step_up {
            StepUp::Never => false,
            StepUp::WhenUpgradingOrCanceling => upgrade_or_cancel,
            StepUp::Always | StepUp::WhenGranting => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(role: Option<Role>, state: OrgState, acting_on_self: bool) -> Facts {
        Facts {
            role,
            state,
            acting_on_self,
        }
    }

    /// Role × operation over every org-scoped row, in an active organization.
    #[test]
    fn matrix_role_by_operation() {
        const OK: Result<(), Denial> = Ok(());
        const OUT: Result<(), Denial> = Err(Denial::NotMember);
        const LOW: Result<(), Denial> = Err(Denial::InsufficientRole(Role::Owner));
        // Columns: owner, admin, viewer, non-member.
        let expected = [
            (
                "listBackendKeys",
                [OK, OK, Err(Denial::InsufficientRole(Role::Admin)), OUT],
            ),
            (
                "createBackendKey",
                [OK, OK, Err(Denial::InsufficientRole(Role::Admin)), OUT],
            ),
            (
                "revokeBackendKey",
                [OK, OK, Err(Denial::InsufficientRole(Role::Admin)), OUT],
            ),
            (
                "createDiagnosticToken",
                [OK, OK, Err(Denial::InsufficientRole(Role::Admin)), OUT],
            ),
            ("getDiagnostics", [OK, OK, OK, OUT]),
            (
                "requestProjectDeletion",
                [OK, OK, Err(Denial::InsufficientRole(Role::Admin)), OUT],
            ),
            ("getProjectDeletion", [OK, OK, OK, OUT]),
            (
                "cancelProjectDeletion",
                [OK, OK, Err(Denial::InsufficientRole(Role::Admin)), OUT],
            ),
            (
                "requestPropertyDeletion",
                [OK, OK, Err(Denial::InsufficientRole(Role::Admin)), OUT],
            ),
            ("getPropertyDeletion", [OK, OK, OK, OUT]),
            ("listProjects", [OK, OK, OK, OUT]),
            (
                "createProject",
                [OK, OK, Err(Denial::InsufficientRole(Role::Admin)), OUT],
            ),
            ("getProject", [OK, OK, OK, OUT]),
            (
                "updateProject",
                [OK, OK, Err(Denial::InsufficientRole(Role::Admin)), OUT],
            ),
            ("listEnvironments", [OK, OK, OK, OUT]),
            ("getEnvironment", [OK, OK, OK, OUT]),
            (
                "updateEnvironment",
                [OK, OK, Err(Denial::InsufficientRole(Role::Admin)), OUT],
            ),
            (
                "rotatePublicId",
                [OK, OK, Err(Denial::InsufficientRole(Role::Admin)), OUT],
            ),
            ("getProjectSettings", [OK, OK, OK, OUT]),
            (
                "updateProjectSettings",
                [OK, OK, Err(Denial::InsufficientRole(Role::Admin)), OUT],
            ),
            ("getOrganization", [OK, OK, OK, OUT]),
            ("updateOrganization", [OK, LOW, LOW, OUT]),
            ("transferOwnership", [OK, LOW, LOW, OUT]),
            ("listMembers", [OK, OK, OK, OUT]),
            ("updateMemberRole", [OK, LOW, LOW, OUT]),
            ("removeMember", [OK, LOW, LOW, OUT]),
            ("listAuditEvents", [OK, LOW, LOW, OUT]),
            ("listReadTokens", [OK, OK, OK, OUT]),
            ("createReadToken", [OK, OK, OK, OUT]),
            ("revokeReadToken", [OK, OK, OK, OUT]),
            ("listInvitations", [OK, LOW, LOW, OUT]),
            ("createInvitation", [OK, LOW, LOW, OUT]),
            ("revokeInvitation", [OK, LOW, LOW, OUT]),
            ("resendInvitation", [OK, LOW, LOW, OUT]),
            ("requestOrganizationDeletion", [OK, LOW, LOW, OUT]),
            ("getOrganizationDeletion", [OK, OK, OK, OUT]),
            ("cancelOrganizationDeletion", [OK, LOW, LOW, OUT]),
            ("keepOrganizationData", [OK, LOW, LOW, OUT]),
            ("getUsage", [OK, OK, OK, OUT]),
            ("listDimensions", [OK, OK, OK, OUT]),
            ("getOverviewReport", [OK, OK, OK, OUT]),
            ("getBreakdownReport", [OK, OK, OK, OUT]),
            (
                "approvePropertyKey",
                [OK, OK, Err(Denial::InsufficientRole(Role::Admin)), OUT],
            ),
            (
                "denyPropertyKey",
                [OK, OK, Err(Denial::InsufficientRole(Role::Admin)), OUT],
            ),
            ("listGoals", [OK, OK, OK, OUT]),
            (
                "createGoal",
                [OK, OK, Err(Denial::InsufficientRole(Role::Admin)), OUT],
            ),
            (
                "updateGoal",
                [OK, OK, Err(Denial::InsufficientRole(Role::Admin)), OUT],
            ),
            (
                "deleteGoal",
                [OK, OK, Err(Denial::InsufficientRole(Role::Admin)), OUT],
            ),
            ("listFunnels", [OK, OK, OK, OUT]),
            (
                "createFunnel",
                [OK, OK, Err(Denial::InsufficientRole(Role::Admin)), OUT],
            ),
            ("getFunnel", [OK, OK, OK, OUT]),
            (
                "updateFunnel",
                [OK, OK, Err(Denial::InsufficientRole(Role::Admin)), OUT],
            ),
            (
                "deleteFunnel",
                [OK, OK, Err(Denial::InsufficientRole(Role::Admin)), OUT],
            ),
            ("getGoalsReport", [OK, OK, OK, OUT]),
            ("getFunnelReport", [OK, OK, OK, OUT]),
            ("listEventNames", [OK, OK, OK, OUT]),
            ("listPropertyKeys", [OK, OK, OK, OUT]),
            ("getTimeseriesReport", [OK, OK, OK, OUT]),
            ("getRangeEstimate", [OK, OK, OK, OUT]),
            ("getRealtimeReport", [OK, OK, OK, OUT]),
            ("getPortfolioReport", [OK, OK, OK, OUT]),
            ("getSubscription", [OK, LOW, LOW, OUT]),
            ("getCheckout", [OK, LOW, LOW, OUT]),
            ("createCheckout", [OK, LOW, LOW, OUT]),
            ("previewPlanChange", [OK, LOW, LOW, OUT]),
            ("changePlan", [OK, LOW, LOW, OUT]),
            ("createExport", [OK, OK, OK, OUT]),
            ("listExports", [OK, OK, OK, OUT]),
            ("getExport", [OK, OK, OK, OUT]),
            ("downloadExport", [OK, OK, OK, OUT]),
        ];
        let scoped = MATRIX.iter().filter(|r| r.org_scoped()).count();
        assert_eq!(scoped, expected.len(), "every scoped row is covered");
        let roles = [
            Some(Role::Owner),
            Some(Role::Admin),
            Some(Role::Viewer),
            None,
        ];
        for (name, outcomes) in expected {
            let rule = rule_for(name).expect("row");
            for (role, outcome) in roles.into_iter().zip(outcomes) {
                let actual = rule.admit(facts(role, OrgState::Active, false)).map(|_| ());
                assert_eq!(actual, outcome, "{name} as {role:?}");
            }
        }
    }

    #[test]
    fn membership_precedes_state_and_state_precedes_role() {
        for rule in MATRIX.iter().filter(|r| r.org_scoped()) {
            for state in [OrgState::Active, OrgState::Deleting, OrgState::Gone] {
                assert_eq!(
                    rule.admit(facts(None, state, true)),
                    Err(Denial::NotMember),
                    "{}: a non-member never learns the state",
                    rule.operation
                );
            }
            for role in Role::ALL {
                if rule.open_while_deleting {
                    continue;
                }
                assert_eq!(
                    rule.admit(facts(Some(role), OrgState::Deleting, false)),
                    Err(Denial::OrganizationDeleting),
                    "{}: deleting answers before the role",
                    rule.operation
                );
                assert_eq!(
                    rule.admit(facts(Some(role), OrgState::Gone, false)),
                    Err(Denial::NotMember)
                );
            }
        }
    }

    /// Only the deletion resource stays open in `deleting.*`, and still by role.
    #[test]
    fn deletion_resource_is_the_only_door_while_deleting() {
        let open: Vec<_> = MATRIX
            .iter()
            .filter(|r| r.open_while_deleting)
            .map(|r| r.operation)
            .collect();
        assert_eq!(
            open,
            [
                "requestOrganizationDeletion",
                "getOrganizationDeletion",
                "cancelOrganizationDeletion"
            ]
        );
        for operation in [
            "getProjectDeletion",
            "requestProjectDeletion",
            "cancelProjectDeletion",
        ] {
            assert_eq!(
                rule_for(operation).expect("row").admit(facts(
                    Some(Role::Owner),
                    OrgState::Deleting,
                    false
                )),
                Err(Denial::OrganizationDeleting)
            );
        }
        let cancel = rule_for("cancelOrganizationDeletion").expect("row");
        assert_eq!(
            cancel.admit(facts(Some(Role::Admin), OrgState::Deleting, false)),
            Err(Denial::InsufficientRole(Role::Owner))
        );
        assert!(!cancel.needs_step_up(None, None));
        let request = rule_for("requestOrganizationDeletion").expect("row");
        assert_eq!(
            request.admit(facts(Some(Role::Owner), OrgState::Deleting, false)),
            Ok(Role::Owner)
        );
        assert!(request.needs_step_up(None, None));
        let keep = rule_for("keepOrganizationData").expect("row");
        assert_eq!(
            keep.admit(facts(Some(Role::Owner), OrgState::Deleting, false)),
            Err(Denial::OrganizationDeleting)
        );
    }

    #[test]
    fn any_member_may_remove_themselves() {
        let rule = rule_for("removeMember").expect("row");
        for role in Role::ALL {
            assert_eq!(
                rule.admit(facts(Some(role), OrgState::Active, true)),
                Ok(role)
            );
        }
    }

    #[test]
    fn step_up_only_where_the_contract_asks() {
        let grant = rule_for("updateMemberRole").expect("row");
        assert!(grant.needs_step_up(Some(Role::Viewer), Some(Role::Admin)));
        assert!(grant.needs_step_up(Some(Role::Admin), Some(Role::Owner)));
        assert!(!grant.needs_step_up(Some(Role::Owner), Some(Role::Admin)));
        assert!(!grant.needs_step_up(Some(Role::Admin), Some(Role::Viewer)));
        assert!(!grant.needs_step_up(Some(Role::Admin), Some(Role::Admin)));
        let invite = rule_for("createInvitation").expect("row");
        assert!(invite.needs_step_up(None, Some(Role::Admin)));
        assert!(invite.needs_step_up(None, Some(Role::Owner)));
        assert!(!invite.needs_step_up(None, Some(Role::Viewer)));
        let transfer = rule_for("transferOwnership").expect("row");
        assert!(transfer.needs_step_up(Some(Role::Owner), Some(Role::Owner)));
        for name in [
            "removeMember",
            "updateOrganization",
            "listMembers",
            "revokeInvitation",
            "resendInvitation",
        ] {
            let rule = rule_for(name).expect("row");
            assert!(!rule.needs_step_up(Some(Role::Owner), None));
        }
    }

    #[test]
    fn plan_step_up_only_for_upgrade_and_cancel() {
        let change = rule_for("changePlan").expect("row");
        assert!(change.needs_plan_step_up(true));
        assert!(!change.needs_plan_step_up(false));
        // Asked as a role change it fails closed.
        assert!(change.needs_step_up(Some(Role::Owner), None));
        let preview = rule_for("previewPlanChange").expect("row");
        assert!(!preview.needs_plan_step_up(true));
        let deletion = rule_for("requestOrganizationDeletion").expect("row");
        assert!(deletion.needs_plan_step_up(false));
    }

    #[test]
    fn lifecycle_and_hold_map_to_access_states() {
        assert_eq!(OrgState::from_lifecycle("active", false), OrgState::Active);
        assert_eq!(OrgState::from_lifecycle("active", true), OrgState::Deleting);
        assert_eq!(
            OrgState::from_lifecycle("deleting.fenced", false),
            OrgState::Deleting
        );
        assert_eq!(OrgState::from_lifecycle("deleted", true), OrgState::Gone);
        assert_eq!(Role::parse("admin"), Some(Role::Admin));
        assert_eq!(Role::parse("root"), None);
    }
}

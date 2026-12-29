//! Organization, member, invitation and audit operations (ticket 1-05).
mod audit;
mod deletion;
mod invitations;
mod members;
mod orgs;
mod read_tokens;
pub mod routes;
pub mod token;
mod usage;
#[cfg(all(test, feature = "test-hooks"))]
mod usage_acceptance_tests;
#[cfg(all(test, feature = "test-hooks"))]
pub(crate) mod usage_fixture;
#[cfg(all(test, feature = "test-hooks"))]
mod usage_http_tests;
pub mod views;

use crate::{
    authz::{self, Scope},
    error::ApiError,
    http::{App, Session},
};
use axum::response::Response;

pub async fn run(
    app: &App,
    name: &str,
    session: &Session,
    path: &str,
    query: &str,
    body: &[u8],
) -> Result<Response, ApiError> {
    let rule = authz::rule(name)?;
    if !rule.org_scoped() {
        return match name {
            "listOrganizations" => orgs::list(app, session).await,
            _ => orgs::create(app, session, body).await,
        };
    }
    // Membership, state and role are answered before the body is looked at.
    let scope = Scope::parse(path);
    let (organization, _) = authz::admit(&app.tenancy, rule, session, scope).await?;
    let request = Scoped {
        app,
        session,
        rule,
        organization,
        target: scope.user,
        invitation: scope.invitation,
    };
    match name {
        "getOrganization" => orgs::get(&request).await,
        "updateOrganization" => orgs::rename(&request, body).await,
        "listMembers" => members::list(&request).await,
        "updateMemberRole" => members::change_role(&request, body).await,
        "removeMember" => members::remove(&request).await,
        "transferOwnership" => members::transfer(&request, body).await,
        "listAuditEvents" => audit::list(&request, query).await,
        "listInvitations" => invitations::list(&request).await,
        "createInvitation" => invitations::create(&request, body).await,
        "revokeInvitation" => invitations::revoke(&request).await,
        "resendInvitation" => invitations::resend(&request).await,
        "requestOrganizationDeletion" => deletion::request(&request).await,
        "getOrganizationDeletion" => deletion::get(&request).await,
        "cancelOrganizationDeletion" => deletion::cancel(&request).await,
        "keepOrganizationData" => deletion::keep_data(&request).await,
        "getUsage" => usage::get(&request).await,
        "listReadTokens" => read_tokens::list(&request).await,
        "createReadToken" => read_tokens::create(&request, body).await,
        "revokeReadToken" => read_tokens::revoke(&request, path).await,
        _ => Err(ApiError::new(
            axum::http::StatusCode::NOT_FOUND,
            "not_found",
        )),
    }
}

/// An admitted request on one organization.
pub struct Scoped<'a> {
    pub app: &'a App,
    pub session: &'a Session,
    pub rule: &'static metrilark_control::authz::Rule,
    pub organization: uuid::Uuid,
    /// `{user_id}` of member routes; None when malformed, which is a 404 there.
    pub target: Option<uuid::Uuid>,
    /// `{invitation_id}` of invitation routes; None when malformed, a 404 too.
    pub invitation: Option<uuid::Uuid>,
}

//! HTTP face of the role matrix (`metrilark_control::authz`): which organization
//! a path names, and how a refusal reads on the wire. Session and CSRF are
//! checked earlier by `http::policy`; membership, state and role here.
use crate::{bearer::Caller, dto, error::ApiError};
use axum::http::StatusCode;
use metrilark_control::authz::{Denial, Role, Rule, rule_for};
use metrilark_storage::tenancy::{PgTenancy, TenancyError};
use serde_json::json;
use uuid::Uuid;

#[cfg(all(test, feature = "test-hooks"))]
pub(crate) mod http_tests;

/// Ids an organization route carries in its path.
#[derive(Debug, Clone, Copy)]
pub struct Scope {
    /// None for a malformed id: such an organization cannot exist, and the
    /// answer must equal the one for a foreign organization.
    pub organization: Option<Uuid>,
    /// The `{user_id}` segment of member routes; None when absent or malformed.
    pub user: Option<Uuid>,
    /// The `{invitation_id}` segment of invitation routes; None when absent or malformed.
    pub invitation: Option<Uuid>,
}
impl Scope {
    /// `/api/v1/orgs/{org_id}[/members/{user_id}|/invitations/{invitation_id}|/…]`.
    pub fn parse(path: &str) -> Self {
        let segments: Vec<&str> = path.split('/').collect();
        let organization = segments.get(4).and_then(|s| dto::parse_id("org", s));
        let id = |prefix: &str| segments.get(6).and_then(|s| dto::parse_id(prefix, s));
        let (user, invitation) = match segments.get(5) {
            Some(&"members") => (id("usr"), None),
            Some(&"invitations") => (None, id("inv")),
            _ => (None, None),
        };
        Self {
            organization,
            user,
            invitation,
        }
    }
}

/// The matrix row of an operation. A route without one is a programming
/// error; it fails closed as 404 rather than running unchecked.
pub fn rule(name: &str) -> Result<&'static Rule, ApiError> {
    rule_for(name).ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "not_found"))
}

/// Read path: admits the caller or refuses with the contract code. Write
/// paths repeat the same rule inside their transaction (storage `guard`).
pub async fn admit(
    tenancy: &PgTenancy,
    rule: &Rule,
    caller: impl Into<Caller<'_>>,
    scope: Scope,
) -> Result<(Uuid, Role), ApiError> {
    let organization = scope
        .organization
        .ok_or(ApiError::from(Denial::NotMember))?;
    let role = match caller.into() {
        Caller::Session(session) => {
            let user = session.view.user.id;
            let acting_on_self = scope.user == Some(user);
            tenancy
                .admit(rule, organization, user, acting_on_self)
                .await?
        }
        Caller::Token(token) => tenancy.admit_read_token(rule, organization, token).await?,
    };
    Ok((organization, role))
}

impl From<Denial> for ApiError {
    fn from(denial: Denial) -> Self {
        match denial {
            Denial::NotMember => Self::new(StatusCode::FORBIDDEN, "not_member"),
            Denial::OrganizationDeleting => {
                Self::new(StatusCode::CONFLICT, "organization_deleting")
            }
            Denial::InsufficientRole(role) => Self {
                details: Some(json!({"required_role": role.as_str()})),
                ..Self::new(StatusCode::FORBIDDEN, "insufficient_role")
            },
        }
    }
}

/// A cancel that missed the copy is retried by the user; the copy is a remote
/// store, so the retry waits longer than a database blip.
const COPY_RETRY_SECS: u64 = 5;

impl From<TenancyError> for ApiError {
    fn from(error: TenancyError) -> Self {
        match error {
            TenancyError::Unavailable => Self::unavailable(),
            TenancyError::Unauthorized => Self::new(StatusCode::UNAUTHORIZED, "unauthorized"),
            TenancyError::ReauthenticationRequired => {
                Self::new(StatusCode::FORBIDDEN, "reauth_required")
            }
            TenancyError::Denied(denial) => denial.into(),
            TenancyError::NotFound => Self::new(StatusCode::NOT_FOUND, "not_found"),
            TenancyError::LastOwner => Self::new(StatusCode::CONFLICT, "last_owner"),
            TenancyError::LimitExceeded => Self::new(StatusCode::CONFLICT, "limit_exceeded"),
            TenancyError::RateLimited { retry_after, scope } => Self {
                retry: Some(retry_after),
                scope: Some(scope.as_str()),
                ..Self::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited")
            },
            TenancyError::Validation(error) => Self::field_owned(error.path, error.code),
            TenancyError::InvalidTarget => Self::field("/user_id", "not_allowed"),
            TenancyError::AlreadyExists => Self::new(StatusCode::CONFLICT, "already_exists"),
            TenancyError::InvalidState => Self::new(StatusCode::CONFLICT, "invalid_state"),
            TenancyError::TokenInvalid => Self::token(),
            TenancyError::LoginRequired => Self::new(StatusCode::CONFLICT, "login_required"),
            TenancyError::EmailMismatch => {
                Self::new(StatusCode::FORBIDDEN, "invitation_email_mismatch")
            }
            TenancyError::InvalidLifecycleState => {
                Self::new(StatusCode::CONFLICT, "invalid_lifecycle_state")
            }
            TenancyError::DeletionNotCancellable => {
                Self::new(StatusCode::CONFLICT, "deletion_not_cancellable")
            }
            TenancyError::SoleOwner(organizations) => {
                let ids: Vec<_> = organizations
                    .iter()
                    .take(10)
                    .map(|id| dto::typeid("org", *id))
                    .collect();
                Self {
                    details: Some(json!({"organizations": ids})),
                    ..Self::new(StatusCode::CONFLICT, "sole_owner")
                }
            }
            TenancyError::CopyUnavailable | TenancyError::LockTimeout => Self {
                retry: Some(COPY_RETRY_SECS),
                ..Self::new(StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable")
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifecycle_outages_include_retry_after() {
        use axum::response::IntoResponse;

        for cause in [TenancyError::CopyUnavailable, TenancyError::LockTimeout] {
            let error = ApiError::from(cause);
            assert_eq!(error.status, StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(error.code, "temporarily_unavailable");
            assert_eq!(error.retry, Some(COPY_RETRY_SECS));
            let response = error.into_response();
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(
                response.headers()["retry-after"],
                COPY_RETRY_SECS.to_string()
            );
        }
    }

    #[test]
    fn scope_reads_ids_from_their_segments_only() {
        let org = Uuid::from_u128(7);
        let user = Uuid::from_u128(9);
        let path = format!(
            "/api/v1/orgs/{}/members/{}",
            dto::typeid("org", org),
            dto::typeid("usr", user)
        );
        let scope = Scope::parse(&path);
        assert_eq!(scope.organization, Some(org));
        assert_eq!(scope.user, Some(user));
        let other = Scope::parse(&format!("/api/v1/orgs/{}/audit", dto::typeid("org", org)));
        assert_eq!(other.user, None);
        let foreign = Scope::parse(&format!("/api/v1/orgs/{}", dto::typeid("usr", org)));
        assert_eq!(foreign.organization, None, "a user id is not an org id");
        let invitation = Uuid::from_u128(11);
        let resend = format!(
            "/api/v1/orgs/{}/invitations/{}/resend",
            dto::typeid("org", org),
            dto::typeid("inv", invitation)
        );
        let scope = Scope::parse(&resend);
        assert_eq!((scope.invitation, scope.user), (Some(invitation), None));
        let wrong = format!(
            "/api/v1/orgs/{}/invitations/{}",
            dto::typeid("org", org),
            dto::typeid("usr", invitation)
        );
        assert_eq!(Scope::parse(&wrong).invitation, None);
    }

    #[test]
    fn denials_keep_their_contract_codes() {
        let cases = [
            (Denial::NotMember, 403, "not_member"),
            (Denial::OrganizationDeleting, 409, "organization_deleting"),
            (
                Denial::InsufficientRole(Role::Owner),
                403,
                "insufficient_role",
            ),
        ];
        for (denial, status, code) in cases {
            let error = ApiError::from(denial);
            assert_eq!(error.status.as_u16(), status);
            assert_eq!(error.code, code);
        }
        let role = ApiError::from(Denial::InsufficientRole(Role::Admin));
        assert_eq!(role.details, Some(json!({"required_role": "admin"})));
    }
}

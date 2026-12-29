//! Organizations, memberships and the organization audit (ticket 1-05). The role
//! matrix itself lives in `metrilark_control::authz`; this module gathers the
//! facts it needs and applies it inside the same transaction as the change.
mod access;
mod account;
mod audit;
pub(crate) mod deletion;
pub(crate) mod guard;
mod invitation_accept;
mod invitation_budget;
mod invitation_close;
mod invitations;
pub(crate) mod letters;
mod members;
pub(crate) mod orgs;
mod read_tokens;
mod usage;

pub use audit::{AuditActor, AuditCursor, AuditEntry, AuditPage};
pub use deletion::{CancelRecoveryWorkerConfigError, DeletionView, Requested};
pub use invitation_close::revoke_pending_for_organization;
pub use invitations::{InvitationLookup, InvitationView, Inviter};
pub use orgs::{BillingState, KeptData};
pub use read_tokens::{ReadToken, ReadTokenCreated, ReadTokenView};
pub use usage::UsageSnapshot;

use crate::auth::{AuthError, PgAuth};
use chrono::{DateTime, Utc};
use metrilark_control::authz::{Denial, Role};
use metrilark_identity::SessionKeys;
use sqlx::Error;
use std::sync::Arc;
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum TenancyError {
    #[error("tenancy_storage_unavailable")]
    Unavailable,
    #[error("lifecycle_lock_timeout")]
    LockTimeout,
    #[error("unauthorized")]
    Unauthorized,
    #[error("reauth_required")]
    ReauthenticationRequired,
    #[error("denied")]
    Denied(Denial),
    #[error("not_found")]
    NotFound,
    /// The organization would be left without an owner (409 `last_owner`).
    #[error("last_owner")]
    LastOwner,
    /// 409 `limit_exceeded`: organizations owned or joined, pending
    /// invitations or seats of an organization.
    #[error("limit_exceeded")]
    LimitExceeded,
    /// 429 `rate_limited` with the budget that ran out.
    #[error("rate_limited")]
    RateLimited { retry_after: u64, scope: RateScope },
    /// 422 `validation_failed`: a field broke a rule of `metrilark_control`.
    #[error("validation")]
    Validation(metrilark_control::project::Validation),
    /// The request names the caller where the operation needs someone else.
    #[error("invalid_target")]
    InvalidTarget,
    /// 409 `already_exists`: a pending invitation to the address, or the
    /// accepting user is already a member.
    #[error("already_exists")]
    AlreadyExists,
    /// 409 `invalid_state`: the invitation is closed.
    #[error("invalid_state")]
    InvalidState,
    /// 422 `token_invalid`: unknown, used, expired, closed, or to a held address.
    #[error("token_invalid")]
    TokenInvalid,
    /// 409 `login_required`: the invited address has an account; sign in first.
    #[error("login_required")]
    LoginRequired,
    /// 403 `invitation_email_mismatch`: signed in under another address.
    #[error("invitation_email_mismatch")]
    EmailMismatch,
    /// 409 `invalid_lifecycle_state`: the deletion operation does not apply now.
    #[error("invalid_lifecycle_state")]
    InvalidLifecycleState,
    /// 409 `deletion_not_cancellable`: the cancel window is over.
    #[error("deletion_not_cancellable")]
    DeletionNotCancellable,
    /// 409 `sole_owner` with the organizations (at most 10) that block it.
    #[error("sole_owner")]
    SoleOwner(Vec<Uuid>),
    /// 503 `temporarily_unavailable`: the cancel could not reach the copy and
    /// was rolled back; the fence now waits at least 72 h.
    #[error("lifecycle_copy_unavailable")]
    CopyUnavailable,
}

/// Which budget a 429 names (OpenAPI `Error.scope`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateScope {
    User,
    Organization,
    Sender,
    Invitation,
}
impl RateScope {
    pub fn as_str(self) -> &'static str {
        match self {
            RateScope::User => "user",
            RateScope::Organization => "organization",
            RateScope::Sender => "sender",
            RateScope::Invitation => "invitation",
        }
    }
}
impl From<metrilark_control::project::Validation> for TenancyError {
    fn from(error: metrilark_control::project::Validation) -> Self {
        Self::Validation(error)
    }
}
impl From<AuthError> for TenancyError {
    fn from(error: AuthError) -> Self {
        match error {
            AuthError::Unauthorized => Self::Unauthorized,
            AuthError::ReauthenticationRequired => Self::ReauthenticationRequired,
            // AuthError::db already logged the cause with its stable code.
            _ => Self::Unavailable,
        }
    }
}
impl From<Denial> for TenancyError {
    fn from(denial: Denial) -> Self {
        Self::Denied(denial)
    }
}
impl TenancyError {
    pub(crate) fn db(error: Error) -> Self {
        let timed_out =
            matches!(&error, Error::Database(db) if db.code().as_deref() == Some("55P03"));
        AuthError::db(error);
        if timed_out {
            Self::LockTimeout
        } else {
            Self::Unavailable
        }
    }
}

/// Same primary pool as auth: the membership check is one more statement on
/// the request that already read the session (ADR-0003 п. 6).
#[derive(Clone)]
pub struct PgTenancy {
    pub(crate) pool: sqlx::PgPool,
    pub(crate) keys: Arc<SessionKeys>,
    cancel_recovery_delays: [std::time::Duration; 5],
    cancel_recovery_timeout: std::time::Duration,
}
impl std::fmt::Debug for PgTenancy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgTenancy").finish_non_exhaustive()
    }
}
impl PgAuth {
    /// `keys` derive the address-budget HMAC of letters to demoted or removed members.
    pub fn tenancy(&self, keys: Arc<SessionKeys>) -> PgTenancy {
        PgTenancy {
            pool: self.pool.clone(),
            keys,
            cancel_recovery_delays: deletion::CANCEL_RECOVERY_DELAYS,
            cancel_recovery_timeout: deletion::CANCEL_RECOVERY_TIMEOUT,
        }
    }
}

#[derive(Debug, Clone)]
pub struct OrganizationView {
    pub id: Uuid,
    pub name: String,
    pub lifecycle_state: String,
    pub created_at: DateTime<Utc>,
}
#[derive(Debug, Clone)]
pub struct DeletionSummary {
    pub requested_at: DateTime<Utc>,
    pub purge_after: DateTime<Utc>,
    pub cancel_pending_at: Option<DateTime<Utc>>,
}
#[derive(Debug, Clone)]
pub struct OrganizationSummary {
    pub id: Uuid,
    pub name: String,
    pub role: Role,
    pub lifecycle_state: String,
    pub deletion: Option<DeletionSummary>,
    pub held_at: Option<DateTime<Utc>>,
}
/// A member as the API may show it. A user under a registry hold, or deleted,
/// is a tombstone: no address and no name (OpenAPI `Member`).
#[derive(Clone)]
pub struct MemberView {
    pub user_id: Uuid,
    pub email: Option<String>,
    pub name: Option<String>,
    pub deleted: bool,
    pub role: Role,
    pub joined_at: DateTime<Utc>,
}
impl std::fmt::Debug for MemberView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemberView")
            .field("user_id", &self.user_id)
            .field("role", &self.role)
            .finish_non_exhaustive()
    }
}

/// Stored roles are a closed CHECK list; anything else means a damaged row.
pub(crate) fn stored_role(value: &str) -> Result<Role, TenancyError> {
    Role::parse(value).ok_or_else(|| AuthError::stored().into())
}

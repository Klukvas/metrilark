//! Read-only API tokens (ADR-0013): a member's own tokens in one organization.
//! The row hangs on the membership, so leaving the organization, account
//! deletion and an organization purge remove it by cascade.
use super::audit::{self, Action};
use super::{PgTenancy, TenancyError, guard};
use crate::auth::transaction;
use chrono::{DateTime, Duration, Utc};
use metrilark_control::{
    authz::Rule,
    read_token::{ACTIVE_LIMIT, Input, Issued},
};
use metrilark_identity::SessionDigest;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct ReadTokenView {
    pub id: Uuid,
    pub name: String,
    pub display_prefix: String,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
}

pub struct ReadTokenCreated {
    pub token: ReadTokenView,
    pub secret: String,
}
impl std::fmt::Debug for ReadTokenCreated {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReadTokenCreated")
            .field("token", &self.token)
            .finish_non_exhaustive()
    }
}

/// A live token as the request found it: whose it is and where it reads.
/// Reports check the row again in their own snapshot (`projects::guard`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadToken {
    pub(crate) id: Uuid,
    pub(crate) organization: Uuid,
    pub(crate) user: Uuid,
    use_is_recorded: bool,
}
impl ReadToken {
    pub fn organization(&self) -> Uuid {
        self.organization
    }
    pub fn user(&self) -> Uuid {
        self.user
    }
}

impl PgTenancy {
    /// The live token of an active, not held user behind the hash of its
    /// secret; None otherwise. The row is found by the unique index on
    /// SHA-256, so response time says nothing about the secret itself.
    pub async fn read_token(&self, hash: &[u8; 32]) -> Result<Option<ReadToken>, TenancyError> {
        let mut tx = self.pool.begin().await.map_err(TenancyError::db)?;
        let row=sqlx::query!("/*cp:tenancy_read_token_lookup*/ SELECT id,organization_id,user_id,last_used_at,now() AS server_now FROM public.api_read_token WHERE token_hash=$1 AND revoked_at IS NULL AND expires_at>now()",hash.as_slice()).fetch_optional(&mut *tx).await.map_err(TenancyError::db)?;
        let Some(row) = row else {
            return Ok(None);
        };
        match guard::active_user(&mut tx, row.user_id).await {
            Ok(()) => {}
            Err(TenancyError::Unauthorized) => return Ok(None),
            Err(error) => return Err(error),
        }
        tx.commit().await.map_err(TenancyError::db)?;
        let hour_ago = row.server_now.ok_or(TenancyError::Unavailable)? - Duration::hours(1);
        Ok(Some(ReadToken {
            id: row.id,
            organization: row.organization_id,
            user: row.user_id,
            use_is_recorded: row.last_used_at.is_some_and(|at| at > hour_ago),
        }))
    }

    /// `last_used_at` moves at most once an hour, so a polling client does not
    /// write a row per report.
    pub async fn record_read_token_use(&self, token: &ReadToken) -> Result<(), TenancyError> {
        if token.use_is_recorded {
            return Ok(());
        }
        sqlx::query!("/*cp:tenancy_read_token_use*/ UPDATE public.api_read_token SET last_used_at=now() WHERE id=$1 AND (last_used_at IS NULL OR last_used_at<=now()-interval '1 hour')",token.id).execute(&self.pool).await.map_err(TenancyError::db)?;
        Ok(())
    }

    /// The caller, already admitted, sees only their own tokens: the active
    /// ones and those that ended within 30 days.
    pub async fn read_tokens(
        &self,
        organization: Uuid,
        user: Uuid,
    ) -> Result<Vec<ReadTokenView>, TenancyError> {
        let rows=sqlx::query!("/*cp:tenancy_read_tokens_list*/ SELECT id,name,display_prefix,created_at,expires_at,last_used_at,revoked_at FROM public.api_read_token WHERE organization_id=$1 AND user_id=$2 AND ((revoked_at IS NULL AND expires_at>=now()-interval '30 days') OR revoked_at>=now()-interval '30 days') ORDER BY (revoked_at IS NULL AND expires_at>now()) DESC,created_at DESC,id DESC LIMIT 100",organization,user).fetch_all(&self.pool).await.map_err(TenancyError::db)?;
        Ok(rows
            .into_iter()
            .map(|r| ReadTokenView {
                id: r.id,
                name: r.name,
                display_prefix: r.display_prefix,
                created_at: r.created_at,
                expires_at: r.expires_at,
                last_used_at: r.last_used_at,
                revoked_at: r.revoked_at,
            })
            .collect())
    }

    /// Lock order: owners and organization ([`guard::enter`]), the caller's
    /// membership, then their `user` row. The last lock is the one a password
    /// change takes: whichever commits second sees the other, so no token
    /// outlives the change. It also makes the limit exact.
    pub async fn create_read_token(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        organization: Uuid,
        input: &Input,
    ) -> Result<ReadTokenCreated, TenancyError> {
        let mut tx = self.pool.begin().await.map_err(TenancyError::db)?;
        let auth = guard::enter(&mut tx, digest, rule, organization, None).await?;
        guard::target(&mut tx, organization, auth.caller).await?;
        transaction::session_locked(&mut tx, digest, false).await?;
        let now = transaction::now(&mut tx).await?;
        let expires_at = input.validate(now)?;
        auth.step_up(rule.needs_step_up(None, None))?;
        let active=sqlx::query!("/*cp:tenancy_read_tokens_active*/ SELECT id FROM public.api_read_token WHERE organization_id=$1 AND user_id=$2 AND revoked_at IS NULL AND expires_at>now()",organization,auth.caller).fetch_all(&mut *tx).await.map_err(TenancyError::db)?;
        if active.len() >= ACTIVE_LIMIT {
            return Err(TenancyError::LimitExceeded);
        }
        let issued = Issued::generate().ok_or(TenancyError::Unavailable)?;
        let r=sqlx::query!("/*cp:tenancy_read_token_insert*/ INSERT INTO public.api_read_token (organization_id,user_id,name,token_hash,display_prefix,expires_at) VALUES ($1,$2,$3,$4,$5,$6) RETURNING id,name,display_prefix,created_at,expires_at,last_used_at,revoked_at",organization,auth.caller,input.name,issued.hash.as_slice(),issued.display_prefix,expires_at).fetch_one(&mut *tx).await.map_err(TenancyError::db)?;
        let token = ReadTokenView {
            id: r.id,
            name: r.name,
            display_prefix: r.display_prefix,
            created_at: r.created_at,
            expires_at: r.expires_at,
            last_used_at: r.last_used_at,
            revoked_at: r.revoked_at,
        };
        let action = Action::ReadTokenCreated {
            expires_at: token.expires_at,
        };
        audit::record(&mut tx, organization, auth.caller, action, token.id).await?;
        guard::commit(tx).await?;
        Ok(ReadTokenCreated {
            token,
            secret: issued.into_secret(),
        })
    }

    /// Another member's token is 404, as one that never existed. A repeat is
    /// a success without a second audit entry.
    pub async fn revoke_read_token(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        organization: Uuid,
        token: Uuid,
    ) -> Result<(), TenancyError> {
        let mut tx = self.pool.begin().await.map_err(TenancyError::db)?;
        let auth = guard::enter(&mut tx, digest, rule, organization, None).await?;
        sqlx::query!("/*cp:tenancy_read_token_own*/ SELECT id FROM public.api_read_token WHERE id=$1 AND organization_id=$2 AND user_id=$3",token,organization,auth.caller).fetch_optional(&mut *tx).await.map_err(TenancyError::db)?.ok_or(TenancyError::NotFound)?;
        auth.step_up(rule.needs_step_up(None, None))?;
        let revoked=sqlx::query!("/*cp:tenancy_read_token_revoke*/ UPDATE public.api_read_token SET revoked_at=now(),revoke_reason='user' WHERE id=$1 AND revoked_at IS NULL",token).execute(&mut *tx).await.map_err(TenancyError::db)?.rows_affected();
        if revoked == 1 {
            let action = Action::ReadTokenRevoked;
            audit::record(&mut tx, organization, auth.caller, action, token).await?;
        }
        guard::commit(tx).await
    }
}

//! Facts the role matrix reads: the caller's membership and the organization's
//! effective state. Never cached (ADR-0003 п. 6): one look per request.
use super::{PgTenancy, ReadToken, TenancyError, stored_role};
use crate::auth::transaction::Tx;
use metrilark_control::authz::{Denial, Facts, OrgState, Role, Rule};
use uuid::Uuid;

impl PgTenancy {
    /// Read path: membership → organization state → role, outside a transaction.
    /// Returns the caller's role when the rule admits them.
    pub async fn admit(
        &self,
        rule: &Rule,
        organization: Uuid,
        user: Uuid,
        acting_on_self: bool,
    ) -> Result<Role, TenancyError> {
        self.admit_up_to(rule, organization, user, acting_on_self, Role::Owner)
            .await
    }

    /// The same path for a read token: whatever its user is, it acts as a
    /// viewer, and only in the organization it was issued for.
    pub async fn admit_read_token(
        &self,
        rule: &Rule,
        organization: Uuid,
        token: &ReadToken,
    ) -> Result<Role, TenancyError> {
        if token.organization() != organization {
            return Err(Denial::NotMember.into());
        }
        self.admit_up_to(rule, organization, token.user(), false, Role::Viewer)
            .await
    }

    async fn admit_up_to(
        &self,
        rule: &Rule,
        organization: Uuid,
        user: Uuid,
        acting_on_self: bool,
        ceiling: Role,
    ) -> Result<Role, TenancyError> {
        let mut tx = self.pool.begin().await.map_err(TenancyError::db)?;
        let role = member_role(&mut tx, organization, user)
            .await?
            .map(|role| role.min(ceiling));
        let state = match role {
            Some(_) => org_state(&mut tx, organization, false).await?,
            None => OrgState::Gone,
        };
        tx.commit().await.map_err(TenancyError::db)?;
        Ok(rule.admit(Facts {
            role,
            state,
            acting_on_self,
        })?)
    }
}

pub(crate) async fn member_role(
    tx: &mut Tx<'_>,
    organization: Uuid,
    user: Uuid,
) -> Result<Option<Role>, TenancyError> {
    let row=sqlx::query!("/*cp:tenancy_member_role*/ SELECT role FROM public.membership WHERE organization_id=$1 AND user_id=$2",organization,user).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?;
    row.map(|r| stored_role(&r.role)).transpose()
}

/// `lock` takes the organization row: membership writers then hold it until
/// COMMIT, so a concurrent lifecycle transition cannot slip in between.
pub(crate) async fn org_state(
    tx: &mut Tx<'_>,
    organization: Uuid,
    lock: bool,
) -> Result<OrgState, TenancyError> {
    let lifecycle = if lock {
        sqlx::query!("/*cp:tenancy_org_state_lock*/ SELECT lifecycle_state FROM public.organization WHERE id=$1 FOR UPDATE",organization).fetch_optional(&mut **tx).await.map_err(TenancyError::db)?.map(|r| r.lifecycle_state)
    } else {
        sqlx::query!(
            "/*cp:tenancy_org_state*/ SELECT lifecycle_state FROM public.organization WHERE id=$1",
            organization
        )
        .fetch_optional(&mut **tx)
        .await
        .map_err(TenancyError::db)?
        .map(|r| r.lifecycle_state)
    };
    let Some(lifecycle) = lifecycle else {
        return Ok(OrgState::Gone);
    };
    let held = !sqlx::query!("/*cp:tenancy_org_hold*/ SELECT held_at FROM public.registry_hold WHERE kind='organization' AND organization_id=$1 AND confirmed_at IS NULL AND voided_at IS NULL",organization).fetch_all(&mut **tx).await.map_err(TenancyError::db)?.is_empty();
    Ok(OrgState::from_lifecycle(&lifecycle, held))
}

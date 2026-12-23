//! Members: the list, role changes, removal and the atomic ownership transfer.
use super::audit::{self, Action};
use super::guard::{Guard, bump, commit, enter, target};
use super::letters::{self, Letter};
use super::{MemberView, PgTenancy, TenancyError, stored_role};
use crate::auth::transaction::Tx;
use chrono::{DateTime, Utc};
use metrilark_control::authz::{Role, Rule};
use metrilark_identity::SessionDigest;
use std::collections::HashMap;
use uuid::Uuid;

/// What the API may say about a person: a tombstone has neither address nor name.
pub(crate) struct Person {
    pub email: Option<String>,
    pub name: Option<String>,
    pub tombstone: bool,
}

/// Users by id, with registry holds applied (ADR-0003 п. 5 шаг 1).
pub(crate) async fn people(
    tx: &mut Tx<'_>,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, Person>, TenancyError> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let users = sqlx::query!(
        "/*cp:tenancy_people*/ SELECT id,email,name,state FROM public.user WHERE id=ANY($1)",
        ids
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(TenancyError::db)?;
    let held: Vec<Uuid>=sqlx::query!("/*cp:tenancy_people_holds*/ SELECT user_id FROM public.registry_hold WHERE kind='user' AND user_id=ANY($1) AND confirmed_at IS NULL AND voided_at IS NULL",ids).fetch_all(&mut **tx).await.map_err(TenancyError::db)?.into_iter().filter_map(|r| r.user_id).collect();
    Ok(users
        .into_iter()
        .map(|u| {
            let tombstone = u.state != "active" || held.contains(&u.id) || u.email.is_none();
            let person = if tombstone {
                Person {
                    email: None,
                    name: None,
                    tombstone,
                }
            } else {
                Person {
                    email: u.email,
                    name: u.name,
                    tombstone,
                }
            };
            (u.id, person)
        })
        .collect())
}

fn view(
    user_id: Uuid,
    role: Role,
    joined_at: DateTime<Utc>,
    person: Option<&Person>,
) -> MemberView {
    MemberView {
        user_id,
        email: person.and_then(|p| p.email.clone()),
        name: person.and_then(|p| p.name.clone()),
        deleted: person.is_none_or(|p| p.tombstone),
        role,
        joined_at,
    }
}

/// At most 500 members, oldest first (OpenAPI `MemberList.maxItems`).
async fn members(tx: &mut Tx<'_>, organization: Uuid) -> Result<Vec<MemberView>, TenancyError> {
    let rows=sqlx::query!("/*cp:tenancy_members*/ SELECT user_id,role,joined_at FROM public.membership WHERE organization_id=$1 ORDER BY joined_at,user_id LIMIT 500",organization).fetch_all(&mut **tx).await.map_err(TenancyError::db)?;
    let ids: Vec<Uuid> = rows.iter().map(|r| r.user_id).collect();
    let people = people(tx, &ids).await?;
    rows.into_iter()
        .map(|r| {
            Ok(view(
                r.user_id,
                stored_role(&r.role)?,
                r.joined_at,
                people.get(&r.user_id),
            ))
        })
        .collect()
}

async fn member(
    tx: &mut Tx<'_>,
    user: Uuid,
    role: Role,
    joined_at: DateTime<Utc>,
) -> Result<MemberView, TenancyError> {
    let people = people(tx, &[user]).await?;
    Ok(view(user, role, joined_at, people.get(&user)))
}

impl PgTenancy {
    /// Caller already admitted as a member.
    pub async fn members(&self, organization: Uuid) -> Result<Vec<MemberView>, TenancyError> {
        let mut tx = self.pool.begin().await.map_err(TenancyError::db)?;
        let list = members(&mut tx, organization).await?;
        tx.commit().await.map_err(TenancyError::db)?;
        Ok(list)
    }

    /// Last-write-wins by target role. Granting admin or owner needs step-up.
    pub async fn change_role(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        organization: Uuid,
        user: Uuid,
        to: Role,
    ) -> Result<MemberView, TenancyError> {
        let mut tx = self.pool.begin().await.map_err(TenancyError::db)?;
        let guard = enter(&mut tx, digest, rule, organization, Some(user)).await?;
        let (from, joined_at) = target(&mut tx, organization, user).await?;
        guard.step_up(rule.needs_step_up(Some(from), Some(to)))?;
        if from != to {
            if from == Role::Owner && guard.last_owner(user) {
                return Err(TenancyError::LastOwner);
            }
            set_role(&mut tx, organization, user, to).await?;
            bump(&mut tx, &[user]).await?;
            let action = Action::MemberRoleChanged { from, to };
            audit::record(&mut tx, organization, guard.caller, action, user).await?;
            if to < from && user != guard.caller {
                letters::queue(&mut tx, &self.keys, Letter::Demoted, user, organization).await?;
            }
        }
        let result = member(&mut tx, user, to, joined_at).await?;
        commit(tx).await?;
        Ok(result)
    }

    /// An owner removes anyone; any member leaves. The last owner stays.
    pub async fn remove_member(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        organization: Uuid,
        user: Uuid,
    ) -> Result<(), TenancyError> {
        let mut tx = self.pool.begin().await.map_err(TenancyError::db)?;
        let guard = enter(&mut tx, digest, rule, organization, Some(user)).await?;
        let (role, _) = target(&mut tx, organization, user).await?;
        guard.step_up(rule.needs_step_up(Some(role), None))?;
        if role == Role::Owner && guard.last_owner(user) {
            return Err(TenancyError::LastOwner);
        }
        sqlx::query!("/*cp:tenancy_member_delete*/ DELETE FROM public.membership WHERE organization_id=$1 AND user_id=$2",organization,user).execute(&mut *tx).await.map_err(TenancyError::db)?;
        bump(&mut tx, &[user]).await?;
        let left = user == guard.caller;
        audit::record(
            &mut tx,
            organization,
            guard.caller,
            Action::MemberRemoved { left },
            user,
        )
        .await?;
        letters::cancel_for_member(&mut tx, user, organization).await?;
        if !left {
            letters::queue(&mut tx, &self.keys, Letter::Removed, user, organization).await?;
        }
        commit(tx).await
    }

    /// Atomic: the member becomes owner and the caller becomes admin, unless
    /// `keep_owner_role`. Returns the members after the change.
    pub async fn transfer_ownership(
        &self,
        digest: &SessionDigest,
        rule: &Rule,
        organization: Uuid,
        user: Uuid,
        keep_owner_role: bool,
    ) -> Result<Vec<MemberView>, TenancyError> {
        let mut tx = self.pool.begin().await.map_err(TenancyError::db)?;
        let guard = enter(&mut tx, digest, rule, organization, Some(user)).await?;
        if user == guard.caller {
            return Err(TenancyError::InvalidTarget);
        }
        let (from, _) = target(&mut tx, organization, user).await?;
        guard.step_up(rule.needs_step_up(Some(from), Some(Role::Owner)))?;
        transfer(&mut tx, &guard, organization, user, from, keep_owner_role).await?;
        let list = members(&mut tx, organization).await?;
        commit(tx).await?;
        Ok(list)
    }
}

async fn transfer(
    tx: &mut Tx<'_>,
    guard: &Guard,
    organization: Uuid,
    user: Uuid,
    from: Role,
    keep_owner_role: bool,
) -> Result<(), TenancyError> {
    if from == Role::Owner && keep_owner_role {
        return Ok(());
    }
    let mut changed = Vec::new();
    if from != Role::Owner {
        set_role(tx, organization, user, Role::Owner).await?;
        changed.push(user);
    }
    if !keep_owner_role {
        set_role(tx, organization, guard.caller, Role::Admin).await?;
        changed.push(guard.caller);
        let action = Action::MemberRoleChanged {
            from: Role::Owner,
            to: Role::Admin,
        };
        audit::record(tx, organization, guard.caller, action, guard.caller).await?;
    }
    bump(tx, &changed).await?;
    audit::record(
        tx,
        organization,
        guard.caller,
        Action::OwnershipTransferred,
        user,
    )
    .await
}

async fn set_role(
    tx: &mut Tx<'_>,
    organization: Uuid,
    user: Uuid,
    role: Role,
) -> Result<(), TenancyError> {
    sqlx::query!("/*cp:tenancy_member_role_update*/ UPDATE public.membership SET role=$3 WHERE organization_id=$1 AND user_id=$2",organization,user,role.as_str()).execute(&mut **tx).await.map_err(TenancyError::db)?;
    Ok(())
}

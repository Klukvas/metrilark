//! Organization audit (ADR-0003 п. 14): a closed list of actions, details built
//! only from identifiers and enumerations, written in the transaction of the
//! change it records. Names are joined at read time, never stored.
use super::{PgTenancy, TenancyError};
use crate::auth::transaction::Tx;
use chrono::{DateTime, Utc};
use metrilark_control::authz::Role;
use serde_json::{Value, json};
use uuid::Uuid;

/// The actions this ticket writes. Each variant fixes its own details shape.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Action {
    OrganizationCreated,
    OrganizationRenamed,
    MemberRoleChanged { from: Role, to: Role },
    MemberRemoved { left: bool },
    OwnershipTransferred,
    MemberInvited,
    InvitationResent,
    InvitationRevoked,
    InvitationAccepted,
    OrganizationDataKept,
    ReadTokenCreated { expires_at: DateTime<Utc> },
    ReadTokenRevoked,
}
impl Action {
    fn name(self) -> &'static str {
        match self {
            Action::OrganizationCreated => "organization.created",
            Action::OrganizationRenamed => "organization.renamed",
            Action::MemberRoleChanged { .. } => "member.role_changed",
            Action::MemberRemoved { .. } => "member.removed",
            Action::OwnershipTransferred => "ownership.transferred",
            Action::MemberInvited => "member.invited",
            Action::InvitationResent => "invitation.resent",
            Action::InvitationRevoked => "invitation.revoked",
            Action::InvitationAccepted => "invitation.accepted",
            Action::OrganizationDataKept => "organization.data_kept",
            Action::ReadTokenCreated { .. } => "read_token.created",
            Action::ReadTokenRevoked => "read_token.revoked",
        }
    }
    fn details(self) -> Value {
        match self {
            Action::MemberRoleChanged { from, to } => {
                json!({"from_role": from.as_str(), "to_role": to.as_str()})
            }
            Action::MemberRemoved { left } => {
                json!({"reason": if left { "left" } else { "removed" }})
            }
            Action::ReadTokenCreated { expires_at } => json!({"expires_at": expires_at}),
            _ => json!({}),
        }
    }
    fn target_type(self) -> &'static str {
        match self {
            Action::OrganizationCreated
            | Action::OrganizationRenamed
            | Action::OrganizationDataKept => "organization",
            Action::MemberInvited
            | Action::InvitationResent
            | Action::InvitationRevoked
            | Action::InvitationAccepted => "invitation",
            Action::ReadTokenCreated { .. } | Action::ReadTokenRevoked => "api_read_token",
            _ => "user",
        }
    }
}

/// Writes one entry by a user actor. `target` is the organization, the member
/// or the invitation, as the action's target type says.
pub(crate) async fn record(
    tx: &mut Tx<'_>,
    organization: Uuid,
    actor: Uuid,
    action: Action,
    target: Uuid,
) -> Result<(), TenancyError> {
    sqlx::query!("/*cp:tenancy_audit_insert*/ INSERT INTO public.audit_event (organization_id,actor_kind,actor_user_id,action,target_type,target_id,details) VALUES ($1,'user',$2,$3,$4,$5,$6)",organization,actor,action.name(),action.target_type(),target,action.details()).execute(&mut **tx).await.map_err(TenancyError::db)?;
    Ok(())
}

/// Writes one entry by the system: what the subscription timer's
/// auto-deletion does besides the lifecycle function (ADR-0007 п. 15).
pub(crate) async fn record_system(
    tx: &mut Tx<'_>,
    organization: Uuid,
    action: Action,
    target: Uuid,
) -> Result<(), TenancyError> {
    sqlx::query!("/*cp:tenancy_audit_system_insert*/ INSERT INTO public.audit_event (organization_id,actor_kind,action,target_type,target_id,details) VALUES ($1,'system',$2,$3,$4,$5)",organization,action.name(),action.target_type(),target,action.details()).execute(&mut **tx).await.map_err(TenancyError::db)?;
    Ok(())
}

/// Position after the last entry of a page: entries are newest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuditCursor {
    pub at: DateTime<Utc>,
    pub id: Uuid,
}
#[derive(Debug, Clone)]
pub struct AuditActor {
    pub user_id: Uuid,
    pub name: Option<String>,
    pub deleted: bool,
}
#[derive(Debug, Clone)]
pub struct AuditEntry {
    pub id: Uuid,
    pub at: DateTime<Utc>,
    pub actor_kind: String,
    pub actor: Option<AuditActor>,
    pub action: String,
    pub target_type: String,
    pub target_id: Option<Uuid>,
    pub details: Value,
}
#[derive(Debug, Clone)]
pub struct AuditPage {
    pub items: Vec<AuditEntry>,
    pub next: Option<AuditCursor>,
}

impl PgTenancy {
    /// Caller already admitted as owner. `limit` is 1..=100.
    pub async fn audit_page(
        &self,
        organization: Uuid,
        cursor: Option<AuditCursor>,
        limit: u32,
    ) -> Result<AuditPage, TenancyError> {
        let limit = limit.clamp(1, 100);
        let before = cursor.map_or(DateTime::<Utc>::MAX_UTC, |c| c.at);
        let before_id = cursor.map_or(Uuid::max(), |c| c.id);
        let mut tx = self.pool.begin().await.map_err(TenancyError::db)?;
        let rows=sqlx::query!("/*cp:tenancy_audit_page*/ SELECT id,at,actor_kind,actor_user_id,action,target_type,target_id,details FROM public.audit_event WHERE organization_id=$1 AND (at,id)<($2,$3) ORDER BY at DESC,id DESC LIMIT $4",organization,before,before_id,i64::from(limit)+1).fetch_all(&mut *tx).await.map_err(TenancyError::db)?;
        let actors: Vec<Uuid> = rows.iter().filter_map(|r| r.actor_user_id).collect();
        let people = super::members::people(&mut tx, &actors).await?;
        tx.commit().await.map_err(TenancyError::db)?;
        let more = rows.len() > limit as usize;
        let items: Vec<AuditEntry> = rows
            .into_iter()
            .take(limit as usize)
            .map(|r| AuditEntry {
                actor: r.actor_user_id.map(|id| {
                    let person = people.get(&id);
                    AuditActor {
                        user_id: id,
                        name: person.and_then(|p| p.name.clone()),
                        deleted: person.is_none_or(|p| p.tombstone),
                    }
                }),
                id: r.id,
                at: r.at,
                actor_kind: r.actor_kind,
                action: r.action,
                target_type: r.target_type,
                target_id: r.target_id,
                details: r.details,
            })
            .collect();
        let next = more
            .then(|| items.last().map(|e| AuditCursor { at: e.at, id: e.id }))
            .flatten();
        Ok(AuditPage { items, next })
    }
}

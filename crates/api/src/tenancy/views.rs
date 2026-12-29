//! JSON shapes of OpenAPI `Organization`, `OrganizationSummary`, `Member`,
//! `Invitation`, `InvitationLookup` and `AuditEvent`. Ids leave as TypeIDs; a
//! tombstone carries no address or name.
use crate::dto::typeid;
use metrilark_identity::email_display;
use metrilark_storage::tenancy::{
    AuditEntry, DeletionView, InvitationLookup, InvitationView, MemberView, OrganizationSummary,
    OrganizationView,
};
use serde_json::{Value, json};

/// `getOrganization` and `updateOrganization` answer 409 in `deleting.*` and
/// under a hold, so both fields are always null here (OpenAPI `Organization`).
pub fn organization(org: &OrganizationView) -> Value {
    json!({
        "id": typeid("org", org.id), "name": org.name, "lifecycle_state": org.lifecycle_state,
        "created_at": org.created_at, "deletion": null, "registry_hold": null,
    })
}

pub fn summary(org: &OrganizationSummary) -> Value {
    let deletion = org.deletion.as_ref().map(|d| {
        json!({
            "state": org.lifecycle_state, "requested_at": d.requested_at,
            "purge_after": d.purge_after, "cancel_pending_at": d.cancel_pending_at,
        })
    });
    json!({
        "id": typeid("org", org.id), "name": org.name, "role": org.role.as_str(),
        "lifecycle_state": org.lifecycle_state, "deletion": deletion,
        "registry_hold": org.held_at.map(|at| json!({"held_at": at})),
    })
}

pub fn member(member: &MemberView) -> Value {
    json!({
        "user_id": typeid("usr", member.user_id), "email": member.email, "name": member.name,
        "user_deleted": member.deleted, "role": member.role.as_str(), "joined_at": member.joined_at,
    })
}

pub fn members(list: &[MemberView]) -> Value {
    json!({"items": list.iter().map(member).collect::<Vec<_>>()})
}

pub fn invitation(invitation: &InvitationView) -> Value {
    let inviter = &invitation.invited_by;
    json!({
        "id": typeid("inv", invitation.id), "email": invitation.email,
        "email_display": invitation.email.as_deref().map(email_display),
        "role": invitation.role.as_str(), "state": invitation.state.as_str(),
        "created_at": invitation.created_at, "expires_at": invitation.expires_at,
        "invited_by": {
            "kind": "user", "user_id": typeid("usr", inviter.user_id),
            "name": inviter.name, "user_deleted": inviter.deleted,
        },
        "delivery": invitation.delivery,
    })
}

pub fn invitations(list: &[InvitationView]) -> Value {
    json!({"items": list.iter().map(invitation).collect::<Vec<_>>()})
}

pub fn lookup(found: &InvitationLookup) -> Value {
    json!({
        "organization_name": found.organization_name, "role": found.role.as_str(),
        "email": found.email.raw(), "email_display": email_display(found.email.raw()),
        "expires_at": found.expires_at,
        "account_exists": found.account_exists,
    })
}

/// TypeID prefix of an audit target; types without a public id stay as UUIDs.
fn target_prefix(target_type: &str) -> Option<&'static str> {
    Some(match target_type {
        "organization" => "org",
        "project" => "prj",
        "user" => "usr",
        "invitation" => "inv",
        "backend_key" => "key",
        "api_read_token" => "rtk",
        "export" => "exp",
        "property_deletion" => "pdl",
        _ => return None,
    })
}

pub fn audit(entry: &AuditEntry) -> Value {
    let actor = match &entry.actor {
        Some(actor) if entry.actor_kind == "user" => json!({
            "kind": "user", "user_id": typeid("usr", actor.user_id),
            "name": actor.name, "user_deleted": actor.deleted,
        }),
        _ => json!({"kind": entry.actor_kind}),
    };
    let target_id = entry.target_id.map_or_else(String::new, |id| {
        target_prefix(&entry.target_type).map_or_else(|| id.to_string(), |p| typeid(p, id))
    });
    let mut value = json!({
        "id": typeid("aud", entry.id), "at": entry.at, "actor": actor, "action": entry.action,
        "target": {"type": entry.target_type, "id": target_id},
    });
    // Actions without details carry no `details` field (OpenAPI `AuditEvent`).
    if entry.details.as_object().is_some_and(|d| !d.is_empty()) {
        value["details"] = entry.details.clone();
    }
    value
}

/// OpenAPI `Deletion`. A cancelled resource answers with `state: active`;
/// `completed_at` is always null in the API (the resource is gone by then).
pub fn deletion(deletion: &DeletionView) -> Value {
    let requested_by = match &deletion.requested_by {
        Some(actor) => json!({
            "kind": "user", "user_id": typeid("usr", actor.user_id),
            "name": actor.name, "user_deleted": actor.deleted,
        }),
        None => json!({"kind": "system"}),
    };
    json!({
        "target": {"type": "organization", "id": typeid("org", deletion.organization)},
        "state": deletion.state, "requested_at": deletion.requested_at,
        "requested_by": requested_by, "purge_after": deletion.purge_after,
        "cancel_pending_at": deletion.cancel_pending_at, "fenced_at": deletion.fenced_at,
        "live_purge_deadline": deletion.live_purge_deadline(), "completed_at": null,
        "backups_expire_by": deletion.backups_expire_by(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use metrilark_control::{authz::Role, invitation::InvitationState};
    use metrilark_identity::EmailForms;
    use metrilark_storage::tenancy::Inviter;
    use uuid::Uuid;

    #[test]
    fn invitation_dtos_compute_display_and_clear_both_forms() {
        let vectors: Value = serde_json::from_str(include_str!(
            "../../../../docs/contracts/fixtures/vectors/auth.json"
        ))
        .expect("auth vectors");
        for vector in vectors["email_display"]
            .as_array()
            .expect("display vectors")
        {
            let email = EmailForms::parse(vector["input"].as_str().expect("input")).expect("email");
            let now = chrono::Utc::now();
            let mut view = InvitationView {
                id: Uuid::nil(),
                email: Some(email.raw().to_owned()),
                role: Role::Viewer,
                state: InvitationState::Pending,
                created_at: now,
                expires_at: now,
                invited_by: Inviter {
                    user_id: Uuid::nil(),
                    name: None,
                    deleted: true,
                },
                delivery: "queued".into(),
            };
            let found = InvitationLookup {
                organization_name: "Team".into(),
                role: Role::Viewer,
                email,
                expires_at: now,
                account_exists: false,
            };
            for dto in [invitation(&view), lookup(&found)] {
                assert_eq!(dto["email"], vector["email"]);
                assert_eq!(dto["email_display"], vector["email_display"]);
            }
            view.email = None;
            view.state = InvitationState::Revoked;
            let retired = invitation(&view);
            assert!(retired["email"].is_null());
            assert!(retired["email_display"].is_null());
        }
    }
}

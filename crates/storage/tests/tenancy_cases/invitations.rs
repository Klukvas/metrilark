//! Invitations by owners: states, step-up, revoke, resend, expiry, the role
//! matrix and IDOR. Shared fixtures for the other invitation scenarios live here.
use super::super::{Person, World, outcome, random_hex, rule};
use chrono::{DateTime, Utc};
use metrilark_control::authz::{Denial, Role};
use metrilark_control::invitation::InvitationState;
use metrilark_control::plan::StubPlan;
use metrilark_identity::{EmailForms, RawToken};
use metrilark_storage::tenancy::{InvitationView, RateScope, TenancyError};
use uuid::Uuid;

pub(crate) fn address(label: &str) -> EmailForms {
    let raw = format!("tenancy105-inv-{label}-{}@example.test", random_hex());
    EmailForms::parse(&raw).expect("fixture address")
}

impl World {
    pub async fn invite(
        &self,
        owner: &Person,
        org: Uuid,
        email: &EmailForms,
        role: Role,
    ) -> Result<InvitationView, TenancyError> {
        let rule = rule("createInvitation");
        let create =
            self.tenancy
                .create_invitation(&owner.digest, rule, org, email, role, &StubPlan);
        create.await
    }
    pub async fn revoke(&self, owner: &Person, org: Uuid, id: Uuid) -> Result<(), TenancyError> {
        let rule = rule("revokeInvitation");
        let revoke = self.tenancy.revoke_invitation(&owner.digest, rule, org, id);
        revoke.await
    }
    pub async fn resend(
        &self,
        owner: &Person,
        org: Uuid,
        id: Uuid,
    ) -> Result<InvitationView, TenancyError> {
        let rule = rule("resendInvitation");
        let resend = self
            .tenancy
            .resend_invitation(&owner.digest, rule, org, id, &StubPlan);
        resend.await
    }
    /// The token the worker would mint, made directly so acceptance can be
    /// tested without SMTP (the worker itself: invitation_mail.rs).
    pub async fn mint(&self, invitation: Uuid) -> RawToken {
        let token = RawToken::generate().expect("token");
        let sql = "INSERT INTO public.one_time_token (kind,invitation_id,token_hash,expires_at) SELECT 'invitation',id,$2,expires_at FROM public.invitation WHERE id=$1";
        let insert = sqlx::query(sql)
            .bind(invitation)
            .bind(token.digest().as_bytes().as_slice());
        insert.execute(&self.db).await.expect("token");
        token
    }
    pub async fn stored(&self, invitation: Uuid) -> (String, Option<DateTime<Utc>>) {
        let sql = "SELECT state,closed_at FROM public.invitation WHERE id=$1";
        let query = sqlx::query_as(sql).bind(invitation);
        query.fetch_one(&self.db).await.expect("invitation")
    }
    pub async fn invitation_letters(&self, invitation: Uuid) -> Vec<String> {
        let sql = "SELECT state FROM public.notification_outbox WHERE invitation_id=$1 ORDER BY created_at,id";
        let query = sqlx::query_scalar(sql).bind(invitation);
        query.fetch_all(&self.db).await.expect("letters")
    }
    /// Moves the invitation's letters an hour and more into the past.
    pub async fn age_letters(&self, invitation: Uuid) {
        let sql = "UPDATE public.notification_outbox SET created_at=created_at-interval '2 hours' WHERE invitation_id=$1";
        let update = sqlx::query(sql).bind(invitation);
        update.execute(&self.db).await.expect("age letters");
    }
    pub async fn expire(&self, invitation: Uuid) {
        let sql = "UPDATE public.invitation SET expires_at=now()-interval '1 second' WHERE id=$1";
        let update = sqlx::query(sql).bind(invitation);
        update.execute(&self.db).await.expect("expire");
    }
}

fn actions(audit: &[(String, serde_json::Value)]) -> Vec<&str> {
    audit.iter().map(|(action, _)| action.as_str()).collect()
}

pub(crate) async fn lifecycle(w: &World) {
    let owner = w.person("inv-owner").await;
    let org = w.organization(&owner).await;
    let guest = address("guest");
    let created = w.invite(&owner, org, &guest, Role::Viewer).await;
    let created = created.expect("a viewer invitation needs no step-up");
    assert_eq!(created.state, InvitationState::Pending);
    assert_eq!(created.delivery, "queued");
    assert_eq!(created.email.as_deref(), Some(guest.raw()));
    assert_eq!(created.invited_by.user_id, owner.id);
    assert_eq!(w.invitation_letters(created.id).await, ["pending"]);
    let shouting = EmailForms::parse(&guest.raw().to_uppercase()).expect("address");
    let twice = w.invite(&owner, org, &shouting, Role::Viewer).await;
    assert!(
        matches!(twice, Err(TenancyError::AlreadyExists)),
        "{twice:?}"
    );
    let admin = w.invite(&owner, org, &address("admin"), Role::Admin).await;
    assert!(matches!(admin, Err(TenancyError::ReauthenticationRequired)));
    w.step_up(&owner).await;
    let admin = w.invite(&owner, org, &address("admin"), Role::Admin).await;
    assert_eq!(admin.expect("with step-up").role, Role::Admin);
    revoke_and_reinvite(w, &owner, org, &guest, created.id).await;
    let audit = w.audit(org).await;
    assert!(
        audit
            .iter()
            .all(|(_, details)| details == &serde_json::json!({}))
    );
    let expected = [
        "organization.created",
        "member.invited",
        "member.invited",
        "invitation.revoked",
        "member.invited",
        "invitation.resent",
        "member.invited",
    ];
    assert_eq!(actions(&audit), expected);
}

/// Revoked, invited again, resent within and after the hour, then expired and
/// replaced by a fresh invitation to the same address.
async fn revoke_and_reinvite(w: &World, owner: &Person, org: Uuid, guest: &EmailForms, id: Uuid) {
    w.revoke(owner, org, id).await.expect("revoke");
    let (state, closed_at) = w.stored(id).await;
    assert_eq!((state.as_str(), closed_at.is_some()), ("revoked", true));
    assert_eq!(w.invitation_letters(id).await, ["cancelled"]);
    let again = w.revoke(owner, org, id).await;
    assert!(matches!(again, Err(TenancyError::InvalidState)));
    let resend = w.resend(owner, org, id).await;
    assert!(matches!(resend, Err(TenancyError::InvalidState)));
    let second = w.invite(owner, org, guest, Role::Viewer).await;
    let second = second.expect("a closed invitation does not block the address");
    let early = w.resend(owner, org, second.id).await;
    match early {
        Err(TenancyError::RateLimited {
            retry_after,
            scope: RateScope::Invitation,
        }) => assert!((1..=3600).contains(&retry_after), "{retry_after}"),
        other => panic!("expected 429 invitation, got {other:?}"),
    }
    w.age_letters(second.id).await;
    let resent = w
        .resend(owner, org, second.id)
        .await
        .expect("an hour later");
    assert_eq!(resent.delivery, "queued");
    assert_eq!(
        w.invitation_letters(second.id).await,
        ["pending", "pending"]
    );
    expire_and_reinvite(w, owner, org, guest, second.id).await;
}

/// Read as expired at once, stored as expired by the next write.
async fn expire_and_reinvite(w: &World, owner: &Person, org: Uuid, guest: &EmailForms, id: Uuid) {
    w.expire(id).await;
    let listed = w.tenancy.invitations(org).await.expect("list");
    let shown = listed.iter().find(|i| i.id == id).expect("listed");
    assert_eq!(
        shown.state,
        InvitationState::Expired,
        "read as expired at once"
    );
    assert_eq!(w.stored(id).await.0, "pending", "not yet stored");
    let third = w.invite(owner, org, guest, Role::Viewer).await;
    let third = third.expect("an expired invitation frees the address");
    assert_eq!(w.stored(id).await.0, "expired");
    assert_eq!(w.invitation_letters(id).await, ["cancelled", "cancelled"]);
    let listed = w.tenancy.invitations(org).await.expect("list");
    assert_eq!(listed[0].id, third.id, "newest first");
    let states: Vec<_> = listed.iter().map(|i| i.state).collect();
    assert!(
        states.contains(&InvitationState::Revoked) && states.contains(&InvitationState::Expired)
    );
}

/// Owner-only, for each invitation operation, through storage.
pub(crate) async fn matrix(w: &World) {
    for role in [
        Some(Role::Owner),
        Some(Role::Admin),
        Some(Role::Viewer),
        None,
    ] {
        let owner = w.person("inv-matrix-owner").await;
        let org = w.organization(&owner).await;
        let pending = w
            .invite(&owner, org, &address("matrix"), Role::Viewer)
            .await;
        let pending = pending.expect("fixture invitation").id;
        w.age_letters(pending).await;
        let caller = match role {
            Some(Role::Owner) => owner,
            Some(other) => {
                let caller = w.person("inv-matrix-caller").await;
                w.join(org, &caller, other).await;
                caller
            }
            None => w.person("inv-matrix-outsider").await,
        };
        let expected = match role {
            None => Err(Denial::NotMember),
            Some(Role::Owner) => Ok(()),
            Some(_) => Err(Denial::InsufficientRole(Role::Owner)),
        };
        let list = w.acting(&caller, org).read("listInvitations").await;
        assert_eq!(outcome(list), expected, "list {role:?}");
        let create = w
            .invite(&caller, org, &address("matrix"), Role::Viewer)
            .await;
        assert_eq!(outcome(create), expected, "create {role:?}");
        let resend = w.resend(&caller, org, pending).await;
        assert_eq!(outcome(resend), expected, "resend {role:?}");
        let revoke = w.revoke(&caller, org, pending).await;
        assert_eq!(outcome(revoke), expected, "revoke {role:?}");
    }
}

/// Another organization's invitation is nobody's here: 404 inside one's own
/// organization, 403 `not_member` when naming the foreign one.
pub(crate) async fn idor(w: &World) {
    let a = w.person("inv-idor-a").await;
    let b = w.person("inv-idor-b").await;
    let org_a = w.organization(&a).await;
    let org_b = w.organization(&b).await;
    let theirs = w.invite(&b, org_b, &address("idor"), Role::Viewer).await;
    let theirs = theirs.expect("fixture").id;
    w.age_letters(theirs).await;
    let revoke = w.revoke(&a, org_a, theirs).await;
    assert!(matches!(revoke, Err(TenancyError::NotFound)), "{revoke:?}");
    let resend = w.resend(&a, org_a, theirs).await;
    assert!(matches!(resend, Err(TenancyError::NotFound)), "{resend:?}");
    let named = w.revoke(&a, org_b, theirs).await;
    assert_eq!(outcome(named), Err(Denial::NotMember));
    let resend = w.resend(&a, org_b, theirs).await;
    assert_eq!(outcome(resend), Err(Denial::NotMember));
    let list = w.acting(&a, org_b).read("listInvitations").await;
    assert_eq!(outcome(list), Err(Denial::NotMember));
    let create = w.invite(&a, org_b, &address("idor"), Role::Viewer).await;
    assert_eq!(outcome(create), Err(Denial::NotMember));
    assert_eq!(w.stored(theirs).await.0, "pending");
    assert_eq!(w.invitation_letters(theirs).await, ["pending"]);
}

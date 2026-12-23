//! The invited side: lookup and acceptance by token, already-members, dead
//! tokens, registry holds, a deleting organization and concurrent acceptance.
use super::super::{World, hold_seq, outcome, rule};
use super::invitations::address;
use metrilark_control::authz::{Denial, Role};
use metrilark_identity::{RawToken, SecretString, StoredPassword, TokenDigest};
use metrilark_storage::auth::{NewSession, SessionView};
use metrilark_storage::tenancy::{TenancyError, revoke_pending_for_organization};
use uuid::Uuid;

pub(crate) fn new_session() -> NewSession {
    NewSession {
        digest: RawToken::generate().expect("token").session_digest(),
        device_label: "Firefox · Linux".into(),
    }
}
pub(crate) fn password() -> StoredPassword {
    StoredPassword {
        phc: SecretString::from("fixture-only-phc-never-an-actual-credential"),
        pepper_kid: 1,
    }
}
impl World {
    pub async fn accept_new(
        &self,
        digest: &TokenDigest,
        name: Option<&str>,
    ) -> Result<SessionView, TenancyError> {
        let (password, new) = (password(), new_session());
        let accept = self
            .tenancy
            .accept_invitation_new(digest, &password, name, &new);
        accept.await
    }
}
fn token_invalid<T: std::fmt::Debug>(result: Result<T, TenancyError>, what: &str) {
    assert!(
        matches!(result, Err(TenancyError::TokenInvalid)),
        "{what}: {result:?}"
    );
}
async fn last_action(w: &World, org: Uuid) -> String {
    w.audit(org).await.pop().expect("audit").0
}

pub(crate) async fn new_and_existing_users(w: &World) {
    let owner = w.person("acc-owner").await;
    let org = w.organization(&owner).await;
    w.step_up(&owner).await;
    let guest = address("acc-new");
    let invited = w
        .invite(&owner, org, &guest, Role::Admin)
        .await
        .expect("invite");
    let token = w.mint(invited.id).await;
    let seen = w
        .tenancy
        .lookup_invitation(&token.digest())
        .await
        .expect("lookup");
    assert_eq!(
        (seen.organization_name.as_str(), seen.role),
        ("Fixture org", Role::Admin)
    );
    assert_eq!(
        (seen.email.raw(), seen.account_exists),
        (guest.raw(), false)
    );
    let accept = w.accept_new(&token.digest(), Some("Guest")).await;
    let view = accept.expect("a new user joins");
    assert_eq!(view.user.email.canonical(), guest.canonical());
    assert_eq!(w.role_of(org, view.user.id).await.as_deref(), Some("admin"));
    assert_eq!(
        w.authz_version(view.user.id).await,
        1,
        "bumped with the membership"
    );
    assert_eq!(w.stored(invited.id).await.0, "accepted");
    assert_eq!(last_action(w, org).await, "invitation.accepted");
    token_invalid(
        w.tenancy.lookup_invitation(&token.digest()).await,
        "spent token",
    );
    existing_user(w, &owner, org).await;
}

async fn existing_user(w: &World, owner: &super::super::Person, org: Uuid) {
    let member = w.person("acc-member").await;
    let invited = w
        .invite(owner, org, &member.email, Role::Viewer)
        .await
        .expect("invite");
    let token = w.mint(invited.id).await;
    let seen = w
        .tenancy
        .lookup_invitation(&token.digest())
        .await
        .expect("lookup");
    assert!(seen.account_exists);
    let anonymous = w.accept_new(&token.digest(), None).await;
    assert!(matches!(anonymous, Err(TenancyError::LoginRequired)));
    let other = w.person("acc-other").await;
    let wrong = w
        .tenancy
        .accept_invitation(&token.digest(), &other.digest)
        .await;
    assert!(
        matches!(wrong, Err(TenancyError::EmailMismatch)),
        "{wrong:?}"
    );
    w.tenancy
        .lookup_invitation(&token.digest())
        .await
        .expect("neither refusal spent the token");
    let before = w.authz_version(member.id).await;
    let joined = w
        .tenancy
        .accept_invitation(&token.digest(), &member.digest)
        .await;
    joined.expect("the invited address joins");
    assert_eq!(w.role_of(org, member.id).await.as_deref(), Some("viewer"));
    assert_eq!(w.authz_version(member.id).await, before + 1);
    already_member(w, owner, org, &member).await;
}

/// Invited again while already a member: the token is spent, 409.
async fn already_member(
    w: &World,
    owner: &super::super::Person,
    org: Uuid,
    member: &super::super::Person,
) {
    let again = w
        .invite(owner, org, &member.email, Role::Admin)
        .await
        .expect("invite");
    let token = w.mint(again.id).await;
    let twice = w
        .tenancy
        .accept_invitation(&token.digest(), &member.digest)
        .await;
    assert!(
        matches!(twice, Err(TenancyError::AlreadyExists)),
        "{twice:?}"
    );
    token_invalid(
        w.tenancy.lookup_invitation(&token.digest()).await,
        "spent by 409",
    );
    assert_eq!(w.role_of(org, member.id).await.as_deref(), Some("viewer"));
    assert_eq!(w.stored(again.id).await.0, "accepted");
    assert!(
        w.scalar::<bool>(
            "SELECT closed_at IS NOT NULL FROM public.invitation WHERE id=$1",
            again.id
        )
        .await
    );
    w.invite(owner, org, &member.email, Role::Viewer)
        .await
        .expect("closed invitation releases duplicate-address block");
}

/// Unknown, expired, revoked and accepted tokens give one and the same answer.
pub(crate) async fn dead_tokens_look_alike(w: &World) {
    let owner = w.person("dead-owner").await;
    let org = w.organization(&owner).await;
    let unknown = RawToken::generate().expect("token").digest();
    let expired = w
        .invite(&owner, org, &address("dead-expired"), Role::Viewer)
        .await
        .expect("invite");
    let expired_token = w.mint(expired.id).await;
    w.expire(expired.id).await;
    let revoked = w
        .invite(&owner, org, &address("dead-revoked"), Role::Viewer)
        .await
        .expect("invite");
    let revoked_token = w.mint(revoked.id).await;
    w.revoke(&owner, org, revoked.id).await.expect("revoke");
    let digests: [(&str, TokenDigest); 3] = [
        ("unknown", unknown),
        ("expired", expired_token.digest()),
        ("revoked", revoked_token.digest()),
    ];
    for (what, digest) in digests {
        token_invalid(w.tenancy.lookup_invitation(&digest).await, what);
        token_invalid(w.accept_new(&digest, None).await, what);
        token_invalid(
            w.tenancy.accept_invitation(&digest, &owner.digest).await,
            what,
        );
    }
}

/// An address under a registry hold: inviting looks the same, the token is dead
/// until the hold is voided (OpenAPI `createInvitation`, gate N3-11).
pub(crate) async fn held_address(w: &World) {
    let owner = w.person("hold-owner").await;
    let held = w.person("hold-target").await;
    let org = w.organization(&owner).await;
    let seq = hold_seq();
    let sql = "INSERT INTO public.registry_hold (registry_seq,kind,user_id) VALUES ($1,'user',$2)";
    sqlx::query(sql)
        .bind(seq)
        .bind(held.id)
        .execute(&w.db)
        .await
        .expect("hold");
    let invited = w.invite(&owner, org, &held.email, Role::Viewer).await;
    let invited = invited.expect("the same 201 as for any address");
    let token = w.mint(invited.id).await;
    token_invalid(w.tenancy.lookup_invitation(&token.digest()).await, "held");
    token_invalid(w.accept_new(&token.digest(), None).await, "held, anonymous");
    let sql = "UPDATE public.registry_hold SET voided_at=now() WHERE registry_seq=$1";
    sqlx::query(sql)
        .bind(seq)
        .execute(&w.db)
        .await
        .expect("void");
    let seen = w.tenancy.lookup_invitation(&token.digest()).await;
    assert!(seen.expect("voided hold").account_exists);
    let joined = w
        .tenancy
        .accept_invitation(&token.digest(), &held.digest)
        .await;
    joined.expect("accepted after the hold is voided");
}

/// `deleting.scheduled` freezes invitations; part B revokes the pending ones.
pub(crate) async fn deleting_organization(w: &World) {
    let owner = w.person("del-owner").await;
    let guest = w.person("del-guest").await;
    let org = w.organization(&owner).await;
    let invited = w
        .invite(&owner, org, &guest.email, Role::Viewer)
        .await
        .expect("invite");
    let token = w.mint(invited.id).await;
    let sql = "UPDATE public.organization SET lifecycle_state='deleting.scheduled' WHERE id=$1";
    sqlx::query(sql)
        .bind(org)
        .execute(&w.db)
        .await
        .expect("deleting");
    let deleting = Err(Denial::OrganizationDeleting);
    let create = w
        .invite(&owner, org, &address("del-new"), Role::Viewer)
        .await;
    assert_eq!(outcome(create), deleting);
    assert_eq!(outcome(w.revoke(&owner, org, invited.id).await), deleting);
    assert_eq!(outcome(w.resend(&owner, org, invited.id).await), deleting);
    let list = w.acting(&owner, org).read("listInvitations").await;
    assert_eq!(outcome(list), deleting);
    let accept = w
        .tenancy
        .accept_invitation(&token.digest(), &guest.digest)
        .await;
    assert_eq!(outcome(accept), deleting);
    let mut tx = w.db.begin().await.expect("tx");
    let revoked = revoke_pending_for_organization(&mut tx, org)
        .await
        .expect("revoke all");
    tx.commit().await.expect("commit");
    assert_eq!(revoked, [invited.id]);
    assert_eq!(w.stored(invited.id).await.0, "revoked");
    assert_eq!(w.invitation_letters(invited.id).await, ["cancelled"]);
    token_invalid(
        w.tenancy.lookup_invitation(&token.digest()).await,
        "revoked by deletion",
    );
}

/// Two acceptances of one token, and acceptance against revocation: exactly
/// one outcome wins and no membership appears twice or after a revocation.
pub(crate) async fn races(w: &World) {
    for round in 0..8 {
        let owner = w.person("race-inv-owner").await;
        let org = w.organization(&owner).await;
        let guest = address("race");
        let invited = w
            .invite(&owner, org, &guest, Role::Viewer)
            .await
            .expect("invite");
        let token = w.mint(invited.id).await;
        let digest = token.digest();
        let (first, second) =
            tokio::join!(w.accept_new(&digest, None), w.accept_new(&digest, None));
        let wins = [first.is_ok(), second.is_ok()]
            .iter()
            .filter(|ok| **ok)
            .count();
        assert_eq!(wins, 1, "round {round}: {first:?} / {second:?}");
        let loser = first.err().or(second.err()).expect("one loser");
        assert!(
            matches!(loser, TenancyError::TokenInvalid),
            "round {round}: {loser:?}"
        );
        let sql = "SELECT count(*) FROM public.membership m JOIN public.user u ON u.id=m.user_id WHERE m.organization_id=$1 AND u.email_canonical=$2";
        let joined: i64 = sqlx::query_scalar(sql)
            .bind(org)
            .bind(guest.canonical())
            .fetch_one(&w.db)
            .await
            .expect("count");
        assert_eq!(joined, 1, "round {round}");
        accept_against_revoke(w, round).await;
    }
}

async fn accept_against_revoke(w: &World, round: usize) {
    let owner = w.person("race-rev-owner").await;
    let guest = w.person("race-rev-guest").await;
    let org = w.organization(&owner).await;
    let invited = w
        .invite(&owner, org, &guest.email, Role::Viewer)
        .await
        .expect("invite");
    let token = w.mint(invited.id).await;
    let revoke =
        w.tenancy
            .revoke_invitation(&owner.digest, rule("revokeInvitation"), org, invited.id);
    let digest = token.digest();
    let accept = w.tenancy.accept_invitation(&digest, &guest.digest);
    let (accepted, revoked) = tokio::join!(accept, revoke);
    let member = w.role_of(org, guest.id).await.is_some();
    let state = w.stored(invited.id).await.0;
    match (accepted, revoked) {
        (Ok(()), Err(TenancyError::InvalidState)) => assert!(member && state == "accepted"),
        (Err(TenancyError::TokenInvalid), Ok(())) => assert!(!member && state == "revoked"),
        other => panic!("round {round}: {other:?}"),
    }
}

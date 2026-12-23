//! Tenancy scenarios, by behaviour. Each builds its own organizations.
use super::{Person, World, hold_seq, outcome};
use metrilark_control::authz::{Denial, Role};
use metrilark_control::plan::StubPlan;
use metrilark_storage::tenancy::{RateScope, TenancyError};
use serde_json::json;
use uuid::Uuid;
pub(crate) mod account;
pub(crate) mod billing_retention;
pub(crate) mod cancel_recovery;
pub(crate) mod deletion;
pub(crate) mod export_deletion_schema;
pub(crate) mod invitation_accept;
pub(crate) mod invitation_limits;
pub(crate) mod invitation_mail;
pub(crate) mod invitations;
pub(crate) mod lifecycle_races;
pub(crate) mod owner_assign;
pub(crate) mod quota_notices;
pub(crate) mod quota_retention;
mod races;
pub(crate) mod retention;
pub(crate) mod usage_adjust;
pub(crate) use races::{concurrent_owners, concurrent_transfer};

const UNKNOWN_ORG: Uuid = Uuid::from_u128(0x0190_0000_0000_7000_8000_0000_0000_0001);

pub(crate) async fn creation(w: &World) {
    let founder = w.person("founder").await;
    let before = w.authz_version(founder.id).await;
    let first = w.organization(&founder).await;
    let second = w.organization(&founder).await;
    let sql = "SELECT id,trial_eligible FROM public.organization WHERE created_by=$1 ORDER BY created_at,id";
    let trial: Vec<(Uuid, bool)> = sqlx::query_as(sql)
        .bind(founder.id)
        .fetch_all(&w.db)
        .await
        .expect("orgs");
    assert_eq!(
        trial,
        [(first, true), (second, false)],
        "one trial per user"
    );
    let sql = "SELECT trial_used_at IS NOT NULL FROM public.user WHERE id=$1";
    let used: bool = sqlx::query_scalar(sql)
        .bind(founder.id)
        .fetch_one(&w.db)
        .await
        .expect("trial_used_at");
    assert!(used);
    assert_eq!(w.role_of(first, founder.id).await.as_deref(), Some("owner"));
    assert_eq!(w.authz_version(founder.id).await, before + 2);
    let created = ("organization.created".to_owned(), json!({}));
    assert_eq!(w.audit(first).await, [created]);
    let listed = w.tenancy.organizations(founder.id).await.expect("list");
    assert_eq!(listed.len(), 2);
    assert!(
        listed
            .iter()
            .all(|o| o.role == Role::Owner && o.deletion.is_none())
    );
}

pub(crate) async fn creation_limits(w: &World) {
    let busy = w.person("busy").await;
    let create = || {
        w.tenancy
            .create_organization(&busy.digest, "Daily", &StubPlan)
    };
    for _ in 0..3 {
        create().await.expect("within the daily budget");
    }
    match create().await {
        Err(TenancyError::RateLimited {
            retry_after,
            scope: RateScope::User,
        }) => {
            assert!((1..=86_400).contains(&retry_after), "{retry_after}")
        }
        other => panic!("expected 429, got {other:?}"),
    }
    for _ in 3..10 {
        w.organization(&busy).await;
    }
    w.allow_creation(&busy).await;
    assert!(matches!(create().await, Err(TenancyError::LimitExceeded)));
}

/// The caller of one matrix row: an owner, an admin, a viewer or an outsider.
async fn matrix_caller(w: &World, org: Uuid, owner: Person, role: Option<Role>) -> Person {
    let caller = match role {
        Some(Role::Owner) => owner,
        Some(other) => {
            let caller = w.person("matrix-caller").await;
            w.join(org, &caller, other).await;
            caller
        }
        None => w.person("matrix-outsider").await,
    };
    w.step_up(&caller).await;
    caller
}

/// Role × operation through storage, each caller in a fresh organization.
pub(crate) async fn role_matrix(w: &World) {
    for role in [
        Some(Role::Owner),
        Some(Role::Admin),
        Some(Role::Viewer),
        None,
    ] {
        let owner = w.person("matrix-owner").await;
        let org = w.organization(&owner).await;
        let target = w.person("matrix-target").await;
        w.join(org, &target, Role::Viewer).await;
        let caller = matrix_caller(w, org, owner, role).await;
        let expect = |owner_only: bool| match role {
            None => Err(Denial::NotMember),
            Some(Role::Viewer | Role::Admin) if owner_only => {
                Err(Denial::InsufficientRole(Role::Owner))
            }
            Some(_) => Ok(()),
        };
        let a = w.acting(&caller, org);
        for (name, owner_only) in [
            ("getOrganization", false),
            ("listMembers", false),
            ("listAuditEvents", true),
        ] {
            assert_eq!(
                outcome(a.read(name).await),
                expect(owner_only),
                "{name} {role:?}"
            );
        }
        assert_eq!(outcome(a.rename("Renamed").await), expect(true), "{role:?}");
        let same = a.set(target.id, Role::Viewer).await;
        assert_eq!(outcome(same), expect(true), "{role:?}");
        let transfer = a.transfer(target.id, true).await;
        assert_eq!(outcome(transfer), expect(true), "{role:?}");
        assert_eq!(outcome(a.remove(target.id).await), expect(true), "{role:?}");
    }
}

/// A member of A naming B's organization, or B's member inside A.
pub(crate) async fn idor(w: &World) {
    let a = w.person("idor-a").await;
    let b = w.person("idor-b").await;
    let b_member = w.person("idor-b-member").await;
    let org_a = w.organization(&a).await;
    let org_b = w.organization(&b).await;
    w.join(org_b, &b_member, Role::Viewer).await;
    w.step_up(&a).await;
    for org in [org_b, UNKNOWN_ORG] {
        let foreign = w.acting(&a, org);
        let not_member = Err(Denial::NotMember);
        for name in ["getOrganization", "listMembers", "listAuditEvents"] {
            assert_eq!(outcome(foreign.read(name).await), not_member);
        }
        assert_eq!(outcome(foreign.rename("x").await), not_member);
        let set = foreign.set(b_member.id, Role::Viewer).await;
        assert_eq!(outcome(set), not_member);
        assert_eq!(outcome(foreign.remove(b_member.id).await), not_member);
        assert_eq!(
            outcome(foreign.transfer(b_member.id, true).await),
            not_member
        );
    }
    // Inside A, B's member is nobody: 404, and nothing changes in B.
    let own = w.acting(&a, org_a);
    let set = own.set(b_member.id, Role::Admin).await;
    assert!(matches!(set, Err(TenancyError::NotFound)));
    assert!(matches!(
        own.remove(b_member.id).await,
        Err(TenancyError::NotFound)
    ));
    let transfer = own.transfer(b_member.id, true).await;
    assert!(matches!(transfer, Err(TenancyError::NotFound)));
    assert_eq!(
        w.role_of(org_b, b_member.id).await.as_deref(),
        Some("viewer")
    );
    assert_eq!(w.audit(org_b).await.len(), 1, "only organization.created");
}

fn role_change(from: &str, to: &str) -> (String, serde_json::Value) {
    let details = json!({"from_role": from, "to_role": to});
    ("member.role_changed".to_owned(), details)
}

pub(crate) async fn role_changes(w: &World) {
    let owner = w.person("roles-owner").await;
    let member = w.person("roles-member").await;
    let org = w.organization(&owner).await;
    w.join(org, &member, Role::Viewer).await;
    let a = w.acting(&owner, org);
    let version = w.authz_version(member.id).await;
    let grant = a.set(member.id, Role::Admin).await;
    assert!(matches!(grant, Err(TenancyError::ReauthenticationRequired)));
    assert_eq!(w.role_of(org, member.id).await.as_deref(), Some("viewer"));
    w.step_up(&owner).await;
    let view = a.set(member.id, Role::Admin).await.expect("grant");
    assert_eq!(
        (view.role, view.deleted, view.email.is_some()),
        (Role::Admin, false, true)
    );
    assert_eq!(w.authz_version(member.id).await, version + 1);
    assert!(
        w.letters(org, member.id).await.is_empty(),
        "a promotion sends nothing"
    );
    let sql = "UPDATE public.auth_session SET reauth_at=to_timestamp(0) WHERE id_hash=$1";
    let expire = sqlx::query(sql).bind(owner.digest.as_bytes().as_slice());
    expire.execute(&w.db).await.expect("expire step-up");
    a.set(member.id, Role::Viewer)
        .await
        .expect("demotion needs no step-up");
    assert_eq!(w.authz_version(member.id).await, version + 2);
    let demoted = ("membership.demoted".to_owned(), "pending".to_owned());
    assert_eq!(w.letters(org, member.id).await, [demoted]);
    let audit = w.audit(org).await;
    assert_eq!(
        audit[1..],
        [
            role_change("viewer", "admin"),
            role_change("admin", "viewer")
        ]
    );
    a.set(member.id, Role::Viewer).await.expect("same role");
    assert_eq!(
        w.audit(org).await.len(),
        3,
        "a no-op change leaves no entry"
    );
}

pub(crate) async fn removal(w: &World) {
    let owner = w.person("removal-owner").await;
    let removed = w.person("removal-removed").await;
    let leaving = w.person("removal-leaving").await;
    let org = w.organization(&owner).await;
    w.join(org, &removed, Role::Admin).await;
    w.join(org, &leaving, Role::Viewer).await;
    let a = w.acting(&owner, org);
    a.set(removed.id, Role::Viewer).await.expect("demote");
    let version = w.authz_version(removed.id).await;
    a.remove(removed.id).await.expect("remove");
    assert_eq!(w.role_of(org, removed.id).await, None);
    assert_eq!(w.authz_version(removed.id).await, version + 1);
    let letters = [
        ("membership.demoted", "cancelled"),
        ("membership.removed", "pending"),
    ]
    .map(|(kind, state)| (kind.to_owned(), state.to_owned()));
    assert_eq!(
        w.letters(org, removed.id).await,
        letters,
        "earlier letters cancelled"
    );
    w.acting(&leaving, org)
        .remove(leaving.id)
        .await
        .expect("leave");
    assert!(
        w.letters(org, leaving.id).await.is_empty(),
        "leaving sends nothing"
    );
    let removals: Vec<_> = w
        .audit(org)
        .await
        .into_iter()
        .filter_map(|(action, details)| (action == "member.removed").then_some(details))
        .collect();
    assert_eq!(
        removals,
        [json!({"reason": "removed"}), json!({"reason": "left"})]
    );
    let gone = w.acting(&removed, org).read("listMembers").await;
    assert_eq!(outcome(gone), Err(Denial::NotMember));
}

pub(crate) async fn last_owner(w: &World) {
    let owner = w.person("last-owner").await;
    let org = w.organization(&owner).await;
    w.step_up(&owner).await;
    let a = w.acting(&owner, org);
    let demote = a.set(owner.id, Role::Admin).await;
    assert!(matches!(demote, Err(TenancyError::LastOwner)));
    assert!(matches!(
        a.remove(owner.id).await,
        Err(TenancyError::LastOwner)
    ));
    let to_self = a.transfer(owner.id, false).await;
    assert!(matches!(to_self, Err(TenancyError::InvalidTarget)));
    let second = w.person("second-owner").await;
    w.join(org, &second, Role::Owner).await;
    a.remove(owner.id).await.expect("one of two owners leaves");
    let alone = w.acting(&second, org).set(second.id, Role::Viewer).await;
    assert!(matches!(alone, Err(TenancyError::LastOwner)));
}

/// Answers of an organization in `deleting.*` or under a registry hold.
async fn frozen(w: &World, org: Uuid, owner: &Person, member: &Person, outsider: &Person) {
    let deleting = Err(Denial::OrganizationDeleting);
    let a = w.acting(owner, org);
    assert_eq!(outcome(a.read("getOrganization").await), deleting);
    let foreign = w.acting(outsider, org).read("getOrganization").await;
    assert_eq!(outcome(foreign), Err(Denial::NotMember));
    assert_eq!(outcome(a.set(member.id, Role::Admin).await), deleting);
    assert_eq!(
        outcome(w.acting(member, org).remove(member.id).await),
        deleting
    );
    assert_eq!(outcome(a.transfer(member.id, true).await), deleting);
}

pub(crate) async fn deleting_freezes(w: &World) {
    let owner = w.person("frozen-owner").await;
    let member = w.person("frozen-member").await;
    let outsider = w.person("frozen-outsider").await;
    let org = w.organization(&owner).await;
    w.join(org, &member, Role::Viewer).await;
    w.step_up(&owner).await;
    let sql = "UPDATE public.organization SET lifecycle_state=$2 WHERE id=$1";
    for (state, hold) in [("deleting.scheduled", false), ("active", true)] {
        let update = sqlx::query(sql).bind(org).bind(state);
        update.execute(&w.db).await.expect("state");
        if hold {
            let sql = "INSERT INTO public.registry_hold (registry_seq,kind,organization_id) VALUES ($1,'organization',$2)";
            let insert = sqlx::query(sql).bind(hold_seq()).bind(org);
            insert.execute(&w.db).await.expect("hold");
        }
        frozen(w, org, &owner, &member, &outsider).await;
        let listed = w.tenancy.organizations(owner.id).await.expect("list");
        let summary = listed.iter().find(|o| o.id == org).expect("still listed");
        assert_eq!(
            (summary.lifecycle_state.as_str(), summary.held_at.is_some()),
            (state, hold)
        );
    }
    assert_eq!(w.role_of(org, member.id).await.as_deref(), Some("viewer"));
}

pub(crate) async fn tombstones(w: &World) {
    let owner = w.person("tomb-owner").await;
    let held = w.person("tomb-held").await;
    let org = w.organization(&owner).await;
    w.join(org, &held, Role::Admin).await;
    let sql = "INSERT INTO public.registry_hold (registry_seq,kind,user_id) VALUES ($1,'user',$2)";
    let insert = sqlx::query(sql).bind(hold_seq()).bind(held.id);
    insert.execute(&w.db).await.expect("hold");
    let members = w.tenancy.members(org).await.expect("members");
    let find = |id: Uuid| members.iter().find(|m| m.user_id == id).expect("listed");
    let tomb = find(held.id);
    assert!(tomb.deleted && tomb.email.is_none() && tomb.name.is_none());
    assert_eq!(tomb.role, Role::Admin, "role and membership survive a hold");
    let alive = find(owner.id);
    assert!(!alive.deleted && alive.email.is_some() && alive.name.is_some());
    w.acting(&owner, org)
        .set(held.id, Role::Viewer)
        .await
        .expect("demote");
    assert!(
        w.letters(org, held.id).await.is_empty(),
        "a held user gets no letters"
    );
}

pub(crate) async fn audit_pages(w: &World) {
    let owner = w.person("audit-owner").await;
    let member = w.person("audit-member").await;
    let org = w.organization(&owner).await;
    w.join(org, &member, Role::Admin).await;
    let a = w.acting(&owner, org);
    a.rename("Second name").await.expect("rename");
    a.set(member.id, Role::Viewer).await.expect("demote");
    let t = &w.tenancy;
    let first = t.audit_page(org, None, 2).await.expect("page");
    let actions: Vec<_> = first.items.iter().map(|e| e.action.as_str()).collect();
    assert_eq!(
        actions,
        ["member.role_changed", "organization.renamed"],
        "newest first"
    );
    let actor = first.items[0].actor.as_ref().expect("user actor");
    assert_eq!((actor.user_id, actor.deleted), (owner.id, false));
    assert_eq!(first.items[0].target_id, Some(member.id));
    let rest = t.audit_page(org, first.next, 2).await.expect("page");
    assert_eq!(rest.items.len(), 1);
    assert_eq!(rest.items[0].action, "organization.created");
    assert!(rest.next.is_none());
}

/// Transferring to an owner while retaining ownership changes no rights or audit.
pub(crate) async fn transfer_to_owner_is_noop(w: &World) {
    let owner = w.person("noop-owner").await;
    let other = w.person("noop-other").await;
    let org = w.organization(&owner).await;
    w.join(org, &other, Role::Owner).await;
    w.step_up(&owner).await;
    let audit = w.audit(org).await;
    let versions = (
        w.authz_version(owner.id).await,
        w.authz_version(other.id).await,
    );
    w.acting(&owner, org)
        .transfer(other.id, true)
        .await
        .expect("no-op transfer");
    assert_eq!(w.audit(org).await, audit);
    assert_eq!(
        (
            w.authz_version(owner.id).await,
            w.authz_version(other.id).await
        ),
        versions
    );
}
